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

use crate::{AgentRegistry, Database, EventBus, LootRecord};

use super::super::transfer::byte_count;
use super::super::{
    AgentResponseEntry, CallbackParser, CommandDispatchError, DownloadState, DownloadTracker,
    LootContext, SYNTHETIC_ZERO_TASK_ID, agent_response_event_with_extra_and_context,
    context_with_snapshot_task_id, enrich_loot_context_with_request_id, insert_loot_record,
    loot_context, loot_new_event, metadata_with_context, non_empty_option,
    persist_agent_response_record, pick_transfer_task_id,
};
use super::emit_fs_response;

pub(super) async fn handle_download(
    registry: &AgentRegistry,
    database: &Database,
    events: &EventBus,
    downloads: &DownloadTracker,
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
                        task_id: context.task_id.clone(),
                        remote_path: remote_path.clone(),
                        expected_size,
                        received_bytes: 0,
                        // 真实路径由 DownloadTracker::start 生成，这里只放占位值。
                        spool_path: std::path::PathBuf::new(),
                        started_at: started_at.clone(),
                    },
                )
                .await
            {
                Ok(()) => {
                    // 补一条传输历史起始行；失败只告警，不影响下载本身。
                    insert_transfer_start(
                        database,
                        agent_id,
                        request_id,
                        &remote_path,
                        expected_size,
                        &started_at,
                        &context,
                    )
                    .await;
                    events.broadcast(download_progress_event(
                        agent_id,
                        u32::from(DemonCommand::CommandFs),
                        request_id,
                        file_id,
                        &remote_path,
                        0,
                        expected_size,
                        "Started",
                        &context,
                    )?);
                }
                Err(CommandDispatchError::DownloadConcurrentLimitExceeded {
                    max_concurrent,
                    ..
                }) => {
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
            // chunk 失败时 tracker 会先把会话摘掉，必须在 append 之前取快照，
            // 否则拿不到 open 时写入的 task_id。
            let snapshot_task_id = downloads
                .state_of(agent_id, file_id)
                .await
                .map(|state| state.task_id)
                .unwrap_or_default();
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
                        &context,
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
                    // 会话已被 tracker 移除，之后不会再有 close 回调，必须在这里收尾。
                    let task_id = pick_transfer_task_id(&snapshot_task_id, &context.task_id);
                    fail_transfer_terminal(database, task_id, &msg).await;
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
                Err(error) => {
                    let task_id = pick_transfer_task_id(&snapshot_task_id, &context.task_id);
                    fail_transfer_terminal(database, task_id, &error.to_string()).await;
                    return Err(error);
                }
            }
        }
        2 => {
            let reason = parser.read_u32("filesystem download close reason")?;
            if let Some(state) = downloads.finish(agent_id, file_id).await {
                // close 可能来自 KCP 2515（request_id 恒为 0）：一律改用 open 时
                // 快照的 task_id，终态行才能和起始行对上。
                let context = context_with_snapshot_task_id(&context, &state.task_id);
                if reason == 0 {
                    let record =
                        match persist_download(database, agent_id, file_id, &state, &context).await
                        {
                            Ok(record) => record,
                            Err(error) => {
                                // 落盘失败也要收尾，否则历史行永远停在 running。
                                fail_transfer_terminal(
                                    database,
                                    &context.task_id,
                                    &format!("persist download failed: {error}"),
                                )
                                .await;
                                return Err(error);
                            }
                        };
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
                        &context,
                    )?);
                } else {
                    // C4：agent 取消下载时立即删除磁盘上的 .part 暂存文件，避免空间泄漏。
                    let _ = tokio::fs::remove_file(&state.spool_path).await;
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
                        &context,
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

/// 在下载会话开启时补一条 `ts_transfers` 起始行。
///
/// 上传路径在提交任务时就建了 pending 行；下载路径此前只广播进度、只在 close 时
/// 尝试更新终态，`update_status_by_task` 因此永远匹配不到行，前端与 AI 的文件
/// 历史里看不到任何下载。这里按 task id 去重，open 回调重放时不会重复插入。
/// 历史属于辅助数据，写失败只告警，不阻断下载本身。
pub async fn insert_transfer_start(
    database: &Database,
    agent_id: u32,
    request_id: u32,
    remote_path: &str,
    expected_size: u64,
    created_at: &str,
    context: &LootContext,
) {
    if context.task_id.is_empty() {
        return;
    }
    // KCP 2515 的派发层固定 request_id = 0；这种情况下合成的兜底 task id 不代
    // 表任何真实任务，建行只会留下一行永远无人收尾的记录。
    if request_id == 0 && context.task_id == SYNTHETIC_ZERO_TASK_ID {
        return;
    }
    match database.transfers().get_by_task_id(&context.task_id).await {
        Ok(Some(_)) => return,
        Ok(None) => {}
        Err(error) => {
            warn!(task_id = %context.task_id, %error, "failed to check transfer history");
            return;
        }
    }
    let record = crate::database::TransferRecord {
        id: None,
        agent_id,
        direction: crate::database::TransferDirection::Download.as_str().to_owned(),
        local_path: String::new(),
        remote_path: remote_path.to_owned(),
        size_bytes: i64::try_from(expected_size).ok(),
        transferred_bytes: 0,
        status: crate::database::TransferStatus::Running.as_str().to_owned(),
        error: None,
        task_id: Some(context.task_id.clone()),
        operator: non_empty_option(&context.operator),
        created_at: created_at.to_owned(),
        finished_at: None,
    };
    if let Err(error) = database.transfers().create(&record).await {
        warn!(task_id = %context.task_id, %error, "failed to insert transfer history");
    }
}

/// 把下载传输历史按 task id 标为失败终态。
///
/// 下载会话在超限或写盘失败时已被 tracker 移除，之后不会再有 close 回调；
/// 不在这里收尾，这一行会永远停在 running。
pub async fn fail_transfer_terminal(database: &Database, task_id: &str, error: &str) {
    if task_id.is_empty() {
        return;
    }
    let finished_at = OffsetDateTime::now_utc().format(&Rfc3339).ok();
    match database
        .transfers()
        .update_status_by_task(
            task_id,
            crate::database::TransferStatus::Failed,
            Some(error),
            None,
            finished_at.as_deref(),
        )
        .await
    {
        Ok(0) => {
            warn!(task_id, "transfer history row not found; open and close used different task ids")
        }
        Ok(_) => {}
        Err(update_error) => {
            warn!(task_id, %update_error, "failed to mark transfer history as failed");
        }
    }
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
    match database
        .transfers()
        .update_status_by_task(task_id, status, error, Some(bytes), finished_at.as_deref())
        .await
    {
        Ok(0) => {
            warn!(task_id, "transfer history row not found; open and close used different task ids")
        }
        Ok(_) => {}
        Err(update_error) => {
            warn!(task_id, %update_error, "failed to update transfer history");
        }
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

pub fn parse_file_open_header(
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

pub fn parse_file_chunk(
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

pub fn parse_file_close(command_id: u32, bytes: &[u8]) -> Result<u32, CommandDispatchError> {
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
pub async fn persist_download(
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
                ],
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
pub async fn take_over_spool_file(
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

// 9 个参数全是事件协议字段，拆成结构体只会在 6 个调用点堆样板代码，故保留平铺签名。
#[allow(clippy::too_many_arguments)]
pub fn download_progress_event(
    agent_id: u32,
    command_id: u32,
    request_id: u32,
    file_id: u32,
    remote_path: &str,
    current_size: u64,
    expected_size: u64,
    state: &str,
    context: &LootContext,
) -> Result<red_cell_common::operator::OperatorMessage, CommandDispatchError> {
    let message = format!(
        "{state} download of file: {remote_path} [{}/{}]",
        byte_count(current_size),
        byte_count(expected_size)
    );
    agent_response_event_with_extra_and_context(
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
        Some(context),
    )
}

pub fn download_complete_event(
    agent_id: u32,
    command_id: u32,
    request_id: u32,
    file_id: u32,
    state: &DownloadState,
    context: &LootContext,
) -> Result<red_cell_common::operator::OperatorMessage, CommandDispatchError> {
    // 只广播定位信息，文件本体已落盘；把整份文件 base64 塞进事件会让
    // WebSocket 帧随文件线性膨胀，大文件必然打爆前端与网络。
    agent_response_event_with_extra_and_context(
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
        Some(context),
    )
}
