//! Handler for the `BeaconOutput` command callback, covering the
//! `Output`/`OutputOem`/`OutputUtf8`/`ErrorMessage` text branches as well as
//! the `File`/`FileWrite`/`FileClose` transfer state machine.

use std::collections::BTreeMap;
use std::path::PathBuf;

use red_cell_common::demon::{DemonCallback, DemonCommand};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tracing::warn;

use super::super::filesystem::{
    download_complete_event, download_progress_event, fail_transfer_terminal,
    insert_transfer_start, parse_file_chunk, parse_file_close, parse_file_open_header,
    persist_download,
};
use super::super::{
    AgentResponseEntry, CallbackParser, CommandDispatchError, DownloadState, DownloadTracker,
    agent_response_event, broadcast_and_persist_agent_response, context_with_snapshot_task_id,
    enrich_loot_context_with_request_id, loot_context, loot_new_event,
    persist_credentials_from_output, pick_transfer_task_id,
};
use crate::{AgentRegistry, Database, EventBus};

pub async fn handle_beacon_output(
    registry: &AgentRegistry,
    database: &Database,
    events: &EventBus,
    downloads: &DownloadTracker,
    agent_id: u32,
    request_id: u32,
    payload: &[u8],
) -> Result<Option<Vec<u8>>, CommandDispatchError> {
    let mut parser = CallbackParser::new(payload, u32::from(DemonCommand::BeaconOutput));
    let callback = parser.read_u32("beacon callback type")?;
    let raw_context = registry.request_context(agent_id, request_id).await;
    let persist_change = raw_context.as_ref().and_then(|ctx| ctx.persist_change.clone());
    // task_id 不能为空：完成/进度事件靠它和前端任务对上号，队列条目被回收时
    // 用 request_id 的十六进制兜底（与 next_task_id 的格式一致）。
    let context = enrich_loot_context_with_request_id(
        &loot_context(registry, agent_id, request_id).await,
        request_id,
    );

    match DemonCallback::try_from(callback).map_err(|error| {
        CommandDispatchError::InvalidCallbackPayload {
            command_id: u32::from(DemonCommand::BeaconOutput),
            message: error.to_string(),
        }
    })? {
        DemonCallback::Output => {
            let output = parser.read_oem_string("beacon output text")?;
            if let Some(change) = persist_change
                && let Err(error) = registry.apply_persistence_change(agent_id, change).await
            {
                warn!(agent_id = format_args!("0x{agent_id:08X}"), %error, "更新 agent 持久化状态失败");
            }
            if !output.is_empty() {
                broadcast_and_persist_agent_response(
                    database,
                    events,
                    AgentResponseEntry {
                        agent_id,
                        command_id: u32::from(DemonCommand::BeaconOutput),
                        request_id,
                        kind: "Good".to_owned(),
                        message: format!("Received Output [{} bytes]:", output.len()),
                        extra: BTreeMap::new(),
                        output: output.clone(),
                    },
                    &context,
                )
                .await?;
                persist_credentials_from_output(
                    database,
                    events,
                    agent_id,
                    u32::from(DemonCommand::BeaconOutput),
                    request_id,
                    &output,
                    &context,
                )
                .await?;
            }
        }
        DemonCallback::OutputOem | DemonCallback::OutputUtf8 => {
            let output = parser.read_utf16("beacon output utf16")?;
            if let Some(change) = persist_change
                && let Err(error) = registry.apply_persistence_change(agent_id, change).await
            {
                warn!(agent_id = format_args!("0x{agent_id:08X}"), %error, "更新 agent 持久化状态失败");
            }
            if !output.is_empty() {
                broadcast_and_persist_agent_response(
                    database,
                    events,
                    AgentResponseEntry {
                        agent_id,
                        command_id: u32::from(DemonCommand::BeaconOutput),
                        request_id,
                        kind: "Good".to_owned(),
                        message: format!("Received Output [{} bytes]:", output.len()),
                        extra: BTreeMap::new(),
                        output: output.clone(),
                    },
                    &context,
                )
                .await?;
                persist_credentials_from_output(
                    database,
                    events,
                    agent_id,
                    u32::from(DemonCommand::BeaconOutput),
                    request_id,
                    &output,
                    &context,
                )
                .await?;
            }
        }
        DemonCallback::ErrorMessage => {
            let output = parser.read_string("beacon error text")?;
            if !output.is_empty() {
                broadcast_and_persist_agent_response(
                    database,
                    events,
                    AgentResponseEntry {
                        agent_id,
                        command_id: u32::from(DemonCommand::BeaconOutput),
                        request_id,
                        kind: "Error".to_owned(),
                        message: format!("Received Output [{} bytes]:", output.len()),
                        extra: BTreeMap::new(),
                        output: output.clone(),
                    },
                    &context,
                )
                .await?;
                persist_credentials_from_output(
                    database,
                    events,
                    agent_id,
                    u32::from(DemonCommand::BeaconOutput),
                    request_id,
                    &output,
                    &context,
                )
                .await?;
            }
        }
        DemonCallback::File => {
            let bytes = parser.read_bytes("beacon file open")?;
            let (file_id, expected_size, remote_path) =
                parse_file_open_header(u32::from(DemonCommand::BeaconOutput), &bytes)?;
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
                        spool_path: PathBuf::new(),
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
                        u32::from(DemonCommand::BeaconOutput),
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
                    events.broadcast(agent_response_event(
                        agent_id,
                        u32::from(DemonCommand::BeaconOutput),
                        request_id,
                        "Error",
                        &msg,
                        None,
                    )?);
                }
                Err(error) => return Err(error),
            }
        }
        DemonCallback::FileWrite => {
            let bytes = parser.read_bytes("beacon file write")?;
            let (file_id, chunk) = parse_file_chunk(u32::from(DemonCommand::BeaconOutput), &bytes)?;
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
                        u32::from(DemonCommand::BeaconOutput),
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
                    events.broadcast(agent_response_event(
                        agent_id,
                        u32::from(DemonCommand::BeaconOutput),
                        request_id,
                        "Error",
                        &msg,
                        None,
                    )?);
                }
                Err(error) => {
                    let task_id = pick_transfer_task_id(&snapshot_task_id, &context.task_id);
                    fail_transfer_terminal(database, task_id, &error.to_string()).await;
                    return Err(error);
                }
            }
        }
        DemonCallback::FileClose => {
            let bytes = parser.read_bytes("beacon file close")?;
            let file_id = parse_file_close(u32::from(DemonCommand::BeaconOutput), &bytes)?;
            if let Some(state) = downloads.finish(agent_id, file_id).await {
                // close 也可能走 KCP 通道：一律改用 open 时快照的 task_id，
                // 终态行才能和起始行对上。
                let context = context_with_snapshot_task_id(&context, &state.task_id);
                let record =
                    match persist_download(database, agent_id, file_id, &state, &context).await {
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
                events.broadcast(loot_new_event(
                    &record,
                    u32::from(DemonCommand::BeaconOutput),
                    state.request_id,
                    &context,
                )?);
                // 历史终态：BeaconOutput 路径同样要落库，否则该路径发起的
                // 下载在前端历史里会永远停在 running。
                let finished_at = OffsetDateTime::now_utc().format(&Rfc3339)?;
                match database
                    .transfers()
                    .update_status_by_task(
                        &context.task_id,
                        crate::database::TransferStatus::Success,
                        None,
                        Some(i64::try_from(state.received_bytes).unwrap_or(i64::MAX)),
                        Some(finished_at.as_str()),
                    )
                    .await
                {
                    Ok(0) => warn!(
                        agent_id = format_args!("{agent_id:08X}"),
                        task_id = %context.task_id,
                        "下载传输历史行不存在；open 与 close 用了不同的 task id"
                    ),
                    Ok(_) => {}
                    Err(error) => {
                        warn!(agent_id = format_args!("{agent_id:08X}"), %error, "更新下载传输历史失败");
                    }
                }
                events.broadcast(download_complete_event(
                    agent_id,
                    u32::from(DemonCommand::BeaconOutput),
                    state.request_id,
                    file_id,
                    &state,
                    &context,
                )?);
            }
        }
    }

    Ok(None)
}
