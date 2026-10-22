//! Download subcommand handler for `CommandFs` callbacks.
//!
//! Handles the `open → write → close` state machine for binary downloads
//! streamed from a Demon agent, along with the payload parsers, the loot
//! persistence, and the operator-facing progress/complete events.

use std::collections::BTreeMap;

use red_cell_common::demon::DemonCommand;
use serde_json::Value;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tracing::warn;

use crate::{
    AgentRegistry, AuditResultStatus, Database, EventBus, LootRecord, PluginRuntime, audit_details,
    parameter_object, record_operator_action,
};

use super::super::transfer::byte_count;
use super::super::{
    AgentResponseEntry, CallbackParser, CommandDispatchError, DownloadState, DownloadTracker,
    LootContext, agent_response_event_with_extra, enrich_loot_context_with_request_id,
    insert_loot_record, loot_context, loot_new_event, metadata_with_context,
    persist_agent_response_record,
};
use super::emit_fs_response;

pub(super) async fn handle_download(
    registry: &AgentRegistry,
    database: &Database,
    events: &EventBus,
    downloads: &DownloadTracker,
    plugins: Option<&PluginRuntime>,
    agent_id: u32,
    request_id: u32,
    parser: &mut CallbackParser<'_>,
) -> Result<(), CommandDispatchError> {
    let context = enrich_loot_context_with_request_id(
        &loot_context(registry, agent_id, request_id).await,
        request_id,
    );
    let mode = parser.read_u32("filesystem download mode")?;
    let file_id = parser.read_u32("filesystem download file id")?;
    match mode {
        0 => {
            let expected_size = parser.read_u64("filesystem download size")?;
            let remote_path = parser.read_utf16("filesystem download path")?;
            let started_at = OffsetDateTime::now_utc().format(&Rfc3339)?;
            match downloads
                .start(
                    agent_id,
                    file_id,
                    DownloadState {
                        request_id,
                        remote_path: remote_path.clone(),
                        expected_size,
                        received_bytes: 0,
                        // 真实路径由 DownloadTracker::start 生成，这里只放占位值。
                        spool_path: std::path::PathBuf::new(),
                        started_at,
                    },
                )
                .await
            {
                Ok(()) => {
                    events.broadcast(download_progress_event(
                        agent_id,
                        u32::from(DemonCommand::CommandFs),
                        request_id,
                        file_id,
                        &remote_path,
                        0,
                        expected_size,
                        "Started",
                    )?);
                }
                Err(
                    ref error @ CommandDispatchError::DownloadConcurrentLimitExceeded {
                        max_concurrent,
                        ..
                    },
                ) => {
                    let msg = format!(
                        "download rejected: concurrent limit exceeded \
                         (file=0x{file_id:08x}, path={remote_path}, limit={max_concurrent})"
                    );
                    warn!(
                        agent_id = format_args!("{agent_id:08X}"),
                        file_id = format_args!("{file_id:08X}"),
                        %remote_path,
                        max_concurrent,
                        "download rejected: per-agent concurrent download limit exceeded"
                    );
                    if let Err(audit_error) = record_operator_action(
                        database,
                        "teamserver",
                        "download.rejected",
                        "agent",
                        Some(format!("{agent_id:08X}")),
                        audit_details(
                            AuditResultStatus::Failure,
                            Some(agent_id),
                            Some("download"),
                            Some(parameter_object([
                                ("limit_type", Value::String("concurrent".to_owned())),
                                ("file_id", Value::String(format!("{file_id:08X}"))),
                                ("file_path", Value::String(remote_path.clone())),
                                ("max_concurrent", Value::Number(max_concurrent.into())),
                                ("error", Value::String(error.to_string())),
                            ])),
                        ),
                    )
                    .await
                    {
                        warn!(
                            agent_id = format_args!("{agent_id:08X}"),
                            %audit_error,
                            "failed to persist download.rejected audit entry"
                        );
                    }
                    emit_fs_response(
                        registry,
                        database,
                        events,
                        agent_id,
                        request_id,
                        "Error",
                        &msg,
                        std::collections::BTreeMap::new(),
                        None,
                    )
                    .await?;
                }
                Err(error) => return Err(error),
            }
        }
        1 => {
            let chunk = parser.read_bytes("filesystem download chunk")?;
            match downloads.append(agent_id, file_id, &chunk).await {
                Ok(state) => {
                    events.broadcast(download_progress_event(
                        agent_id,
                        u32::from(DemonCommand::CommandFs),
                        state.request_id,
                        file_id,
                        &state.remote_path,
                        state.received_bytes,
                        state.expected_size,
                        "InProgress",
                    )?);
                }
                Err(
                    ref error @ (CommandDispatchError::DownloadTooLarge {
                        max_download_bytes, ..
                    }
                    | CommandDispatchError::DownloadAggregateTooLarge {
                        max_total_download_bytes: max_download_bytes,
                        ..
                    }),
                ) => {
                    let limit_type =
                        if matches!(error, CommandDispatchError::DownloadTooLarge { .. }) {
                            "per_download"
                        } else {
                            "aggregate"
                        };
                    let msg = format!(
                        "download rejected: size limit exceeded \
                         (file=0x{file_id:08x}, limit_type={limit_type}, \
                         max_bytes={max_download_bytes})"
                    );
                    warn!(
                        agent_id = format_args!("{agent_id:08X}"),
                        file_id = format_args!("{file_id:08X}"),
                        limit_type,
                        max_download_bytes,
                        "download rejected: download size limit exceeded"
                    );
                    if let Err(audit_error) = record_operator_action(
                        database,
                        "teamserver",
                        "download.rejected",
                        "agent",
                        Some(format!("{agent_id:08X}")),
                        audit_details(
                            AuditResultStatus::Failure,
                            Some(agent_id),
                            Some("download"),
                            Some(parameter_object([
                                ("limit_type", Value::String(limit_type.to_owned())),
                                ("file_id", Value::String(format!("{file_id:08X}"))),
                                ("max_bytes", Value::Number(max_download_bytes.into())),
                                ("error", Value::String(error.to_string())),
                            ])),
                        ),
                    )
                    .await
                    {
                        warn!(
                            agent_id = format_args!("{agent_id:08X}"),
                            %audit_error,
                            "failed to persist download.rejected audit entry"
                        );
                    }
                    emit_fs_response(
                        registry,
                        database,
                        events,
                        agent_id,
                        request_id,
                        "Error",
                        &msg,
                        std::collections::BTreeMap::new(),
                        None,
                    )
                    .await?;
                }
                Err(error) => return Err(error),
            }
        }
        2 => {
            let reason = parser.read_u32("filesystem download close reason")?;
            if let Some(state) = downloads.finish(agent_id, file_id).await {
                if reason == 0 {
                    let record =
                        persist_download(database, agent_id, file_id, &state, &context).await?;
                    // 完成回执必须落库：master 文件页轮询的是 REST
                    // GET /agents/{id}/output，只广播 WebSocket 会让界面一直等到超时。
                    persist_download_outcome(
                        database,
                        &context,
                        agent_id,
                        state.request_id,
                        file_id,
                        &state.remote_path,
                        "Good",
                        &format!("Finished download of file: {}", state.remote_path),
                    )
                    .await?;
                    events.broadcast(loot_new_event(
                        &record,
                        u32::from(DemonCommand::CommandFs),
                        state.request_id,
                        &context,
                    )?);
                    update_transfer_terminal(
                        database,
                        &context.task_id,
                        crate::database::TransferStatus::Success,
                        None,
                        state.received_bytes,
                    )
                    .await;
                    events.broadcast(download_complete_event(
                        agent_id,
                        u32::from(DemonCommand::CommandFs),
                        state.request_id,
                        file_id,
                        &state,
                    )?);
                    if let Some(plugins) = plugins
                        && let Err(error) = plugins.emit_loot_captured(&record).await
                    {
                        warn!(agent_id = format_args!("{agent_id:08X}"), %error, "failed to emit python loot_captured event");
                    }
                } else {
                    // 取消同样要落终态，否则前端会把它当成进度事件一直等下去。
                    persist_download_outcome(
                        database,
                        &context,
                        agent_id,
                        state.request_id,
                        file_id,
                        &state.remote_path,
                        "Error",
                        &format!("Download cancelled by agent: {}", state.remote_path),
                    )
                    .await?;
                    update_transfer_terminal(
                        database,
                        &context.task_id,
                        crate::database::TransferStatus::Cancelled,
                        Some("agent 端取消下载"),
                        state.received_bytes,
                    )
                    .await;
                    events.broadcast(download_progress_event(
                        agent_id,
                        u32::from(DemonCommand::CommandFs),
                        state.request_id,
                        file_id,
                        &state.remote_path,
                        state.received_bytes,
                        state.expected_size,
                        "Removed",
                    )?);
                }
            }
        }
        other => {
            return Err(CommandDispatchError::InvalidCallbackPayload {
                command_id: u32::from(DemonCommand::CommandFs),
                message: format!("unsupported filesystem download mode {other}"),
            });
        }
    }
    Ok(())
}

/// 按 task id 更新传输历史的终态。
///
/// 失败只记录警告：历史是辅助数据，不能因为写历史失败而丢掉已经落盘的下载产物。
async fn update_transfer_terminal(
    database: &Database,
    task_id: &str,
    status: crate::database::TransferStatus,
    error: Option<&str>,
    transferred_bytes: u64,
) {
    if task_id.is_empty() {
        return;
    }
    let bytes = i64::try_from(transferred_bytes).unwrap_or(i64::MAX);
    let finished_at = OffsetDateTime::now_utc().format(&Rfc3339).ok();
    if let Err(update_error) = database
        .transfers()
        .update_status_by_task(task_id, status, error, Some(bytes), finished_at.as_deref())
        .await
    {
        warn!(task_id, %update_error, "failed to update transfer history");
    }
}

/// 把下载终态写进 agent_responses，供 REST /agents/{id}/output 轮询。
///
/// 只落定位字段，不落 MiscData（整份文件的 base64），避免数据库随下载体积膨胀。
/// context 可能因任务队列淘汰而缺少 task_id，这里用 request_id 补齐，
/// 保证与 REST 下发时返回的 task_id 一致。
async fn persist_download_outcome(
    database: &Database,
    context: &LootContext,
    agent_id: u32,
    request_id: u32,
    file_id: u32,
    remote_path: &str,
    kind: &str,
    message: &str,
) -> Result<(), CommandDispatchError> {
    persist_agent_response_record(
        database,
        &AgentResponseEntry {
            agent_id,
            command_id: u32::from(DemonCommand::CommandFs),
            request_id,
            kind: kind.to_owned(),
            message: message.to_owned(),
            extra: BTreeMap::from([
                ("MiscType".to_owned(), Value::String("download".to_owned())),
                ("FileID".to_owned(), Value::String(format!("{file_id:08X}"))),
                ("FileName".to_owned(), Value::String(remote_path.to_owned())),
            ]),
            output: String::new(),
        },
        &enrich_loot_context_with_request_id(context, request_id),
    )
    .await
}

pub(in crate::dispatch) fn parse_file_open_header(
    command_id: u32,
    bytes: &[u8],
) -> Result<(u32, u64, String), CommandDispatchError> {
    if bytes.len() < 8 {
        return Err(CommandDispatchError::InvalidCallbackPayload {
            command_id,
            message: format!("file open payload: expected at least 8 bytes, got {}", bytes.len()),
        });
    }
    let file_id = u32::from_be_bytes(bytes[0..4].try_into().map_err(|_| {
        CommandDispatchError::InvalidCallbackPayload {
            command_id,
            message: "file id parse failure".to_owned(),
        }
    })?);
    let expected_size = u64::from(u32::from_be_bytes(bytes[4..8].try_into().map_err(|_| {
        CommandDispatchError::InvalidCallbackPayload {
            command_id,
            message: "file size parse failure".to_owned(),
        }
    })?));
    let path = String::from_utf8_lossy(&bytes[8..]).trim_end_matches('\0').to_owned();
    Ok((file_id, expected_size, path))
}

pub(in crate::dispatch) fn parse_file_chunk(
    command_id: u32,
    bytes: &[u8],
) -> Result<(u32, Vec<u8>), CommandDispatchError> {
    if bytes.len() < 4 {
        return Err(CommandDispatchError::InvalidCallbackPayload {
            command_id,
            message: format!("file chunk payload: expected at least 4 bytes, got {}", bytes.len()),
        });
    }
    let file_id = u32::from_be_bytes(bytes[0..4].try_into().map_err(|_| {
        CommandDispatchError::InvalidCallbackPayload {
            command_id,
            message: "file id parse failure".to_owned(),
        }
    })?);
    Ok((file_id, bytes[4..].to_vec()))
}

pub(in crate::dispatch) fn parse_file_close(
    command_id: u32,
    bytes: &[u8],
) -> Result<u32, CommandDispatchError> {
    if bytes.len() < 4 {
        return Err(CommandDispatchError::InvalidCallbackPayload {
            command_id,
            message: format!("file close payload: expected 4 bytes, got {}", bytes.len()),
        });
    }
    let file_id = u32::from_be_bytes(bytes[0..4].try_into().map_err(|_| {
        CommandDispatchError::InvalidCallbackPayload {
            command_id,
            message: "file close parse failure".to_owned(),
        }
    })?);
    Ok(file_id)
}

/// 把下载暂存文件接管为 loot 产物，并在 `ts_loot` 中登记。
///
/// 只移动文件、不复制内容：同一卷内用 `rename`，跨卷时退化为
/// 复制 + 删除。这样 GB 级下载不会在落库阶段再吃一份内存/磁盘。
pub(in crate::dispatch) async fn persist_download(
    database: &Database,
    agent_id: u32,
    file_id: u32,
    state: &DownloadState,
    context: &LootContext,
) -> Result<LootRecord, CommandDispatchError> {
    let name = state
        .remote_path
        .replace('\\', "/")
        .rsplit('/')
        .next()
        .unwrap_or(state.remote_path.as_str())
        .trim_end_matches('\0')
        .to_owned();
    let storage_path = take_over_spool_file(database, agent_id, file_id, state, &name).await?;
    insert_loot_record(
        database,
        LootRecord {
            id: None,
            agent_id,
            kind: "download".to_owned(),
            name,
            file_path: Some(state.remote_path.clone()),
            size_bytes: Some(i64::try_from(state.received_bytes).unwrap_or(i64::MAX)),
            captured_at: OffsetDateTime::now_utc().format(&Rfc3339)?,
            data: None,
            storage_path: Some(storage_path.to_string_lossy().into_owned()),
            metadata: Some(metadata_with_context(
                [
                    ("file_id".to_owned(), Value::String(format!("{file_id:08X}"))),
                    ("request_id".to_owned(), Value::String(format!("{:X}", state.request_id))),
                    ("expected_size".to_owned(), Value::String(state.expected_size.to_string())),
                    ("started_at".to_owned(), Value::String(state.started_at.clone())),
                ]
                .into_iter(),
                context,
                state.request_id,
            )),
        },
    )
    .await
}

/// 把暂存文件移动到 loot 目录，返回最终绝对路径。
///
/// 文件名冲突时追加序号，避免同名下载互相覆盖。
pub(in crate::dispatch) async fn take_over_spool_file(
    database: &Database,
    agent_id: u32,
    file_id: u32,
    state: &DownloadState,
    name: &str,
) -> Result<std::path::PathBuf, CommandDispatchError> {
    let loot_dir = database.loot_dir();
    tokio::fs::create_dir_all(&loot_dir).await.map_err(|error| {
        CommandDispatchError::DownloadSpool {
            agent_id,
            file_id,
            message: format!("create loot dir {}: {error}", loot_dir.display()),
        }
    })?;

    let safe_name = sanitize_storage_name(name);
    let mut target = loot_dir.join(format!("{agent_id:08X}-{file_id:08X}-{safe_name}"));
    let mut sequence = 1u32;
    while tokio::fs::try_exists(&target).await.unwrap_or(false) {
        target = loot_dir.join(format!("{agent_id:08X}-{file_id:08X}-{sequence}-{safe_name}"));
        sequence = sequence.saturating_add(1);
        if sequence > u32::MAX / 2 {
            break;
        }
    }

    match tokio::fs::rename(&state.spool_path, &target).await {
        Ok(()) => {}
        Err(_) => {
            // 跨卷（或目标文件系统不支持 rename）时复制后再删除暂存文件。
            tokio::fs::copy(&state.spool_path, &target).await.map_err(|error| {
                CommandDispatchError::DownloadSpool {
                    agent_id,
                    file_id,
                    message: format!(
                        "copy spool {} -> {}: {error}",
                        state.spool_path.display(),
                        target.display()
                    ),
                }
            })?;
            if let Err(error) = tokio::fs::remove_file(&state.spool_path).await {
                tracing::warn!(
                    agent_id,
                    file_id,
                    path = %state.spool_path.display(),
                    %error,
                    "删除下载暂存文件失败"
                );
            }
        }
    }

    Ok(target)
}

/// 清洗落盘文件名：去掉路径分隔符与控制字符，避免逃出 loot 目录。
fn sanitize_storage_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|ch| match ch {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            ch if ch.is_control() => '_',
            ch => ch,
        })
        .collect();
    let trimmed = cleaned.trim_matches(['.', ' ']).to_owned();
    if trimmed.is_empty() { "download.bin".to_owned() } else { trimmed }
}

pub(in crate::dispatch) fn download_progress_event(
    agent_id: u32,
    command_id: u32,
    request_id: u32,
    file_id: u32,
    remote_path: &str,
    current_size: u64,
    expected_size: u64,
    state: &str,
) -> Result<red_cell_common::operator::OperatorMessage, CommandDispatchError> {
    let message = format!(
        "{state} download of file: {remote_path} [{}/{}]",
        byte_count(current_size),
        byte_count(expected_size)
    );
    agent_response_event_with_extra(
        agent_id,
        command_id,
        request_id,
        "Info",
        &message,
        BTreeMap::from([
            ("MiscType".to_owned(), Value::String("download-progress".to_owned())),
            ("FileID".to_owned(), Value::String(format!("{file_id:08X}"))),
            ("FileName".to_owned(), Value::String(remote_path.to_owned())),
            ("CurrentSize".to_owned(), Value::String(current_size.to_string())),
            ("ExpectedSize".to_owned(), Value::String(expected_size.to_string())),
            ("State".to_owned(), Value::String(state.to_owned())),
        ]),
        String::new(),
    )
}

pub(in crate::dispatch) fn download_complete_event(
    agent_id: u32,
    command_id: u32,
    request_id: u32,
    file_id: u32,
    state: &DownloadState,
) -> Result<red_cell_common::operator::OperatorMessage, CommandDispatchError> {
    // 只广播定位信息，文件本体已落盘；把整份文件 base64 塞进事件会让
    // WebSocket 帧随文件线性膨胀，大文件必然打爆前端与网络。
    agent_response_event_with_extra(
        agent_id,
        command_id,
        request_id,
        "Good",
        &format!("Finished download of file: {}", state.remote_path),
        BTreeMap::from([
            ("MiscType".to_owned(), Value::String("download".to_owned())),
            ("FileID".to_owned(), Value::String(format!("{file_id:08X}"))),
            ("FileName".to_owned(), Value::String(state.remote_path.clone())),
            ("SizeBytes".to_owned(), Value::String(state.received_bytes.to_string())),
        ]),
        String::new(),
    )
}
