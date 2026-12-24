//! 2610 剪切板回执的解析、落库与广播。
//!
//! agent 侧把 `common::clipboard::encode_response(&ClipboardResponse)` 的字节
//! 原样放进回调包，本模块负责：
//!
//! 1. 用 `decode_response` 做严格解码，坏包映射成
//!    [`CommandDispatchError::InvalidCallbackPayload`]，不静默吞掉；
//! 2. 把状态码翻译成前端能读的中文 `kind` / `message`；
//! 3. 走 `broadcast_and_persist_agent_response` 先写 `ts_agent_responses`
//!    再广播，刷新页面后仍能查到这条回执。
//!
//! 回执本身不产生二进制响应，返回 `Ok(None)`。

use std::collections::BTreeMap;

use red_cell_common::clipboard::{ClipboardResponse, ClipboardStatus, decode_response};
use red_cell_common::demon::DemonCommand;
use tracing::info;

use crate::{AgentRegistry, Database, EventBus};

use super::{
    AgentResponseEntry, CommandDispatchError, broadcast_and_persist_agent_response, loot_context,
};

/// 2610 命令号，避免在多个返回点重复写 `u32::from(...)`。
const CLIPBOARD_COMMAND_ID: u32 = DemonCommand::CommandClipboard as u32;

/// 把响应状态翻译成 `AgentResponseEntry.kind`（与既有回执的分类保持一致）。
fn status_kind(status: ClipboardStatus) -> &'static str {
    match status {
        // 成功：前端按正常结果展示。
        ClipboardStatus::Ok => "Good",
        // 平台不支持属于环境说明，不是错误，用 Info 避免红色 Toast。
        ClipboardStatus::UnsupportedPlatform => "Info",
        // 文本超限与平台调用失败都是本次操作失败。
        ClipboardStatus::TooLarge | ClipboardStatus::Failed => "Error",
    }
}

/// 把响应状态翻译成一句中文摘要。
fn status_message(status: ClipboardStatus) -> &'static str {
    match status {
        ClipboardStatus::Ok => "剪切板操作成功",
        ClipboardStatus::UnsupportedPlatform => "当前平台不支持剪切板",
        ClipboardStatus::TooLarge => "文本超过 256 KiB 上限",
        ClipboardStatus::Failed => "剪切板操作失败",
    }
}

/// 处理 2610 剪切板回调：解码、落库并广播。
///
/// 与其余三个 KCP 回调（2515 / 2530 / 2560 / 2600）一致，需经
/// `dispatch::mod` 按 `pub(crate)` 转发给 `screen_udp_kcp_dispatch`，
/// 所以这里必须对 crate 可见，不能只对 `dispatch` 子树可见。
pub(crate) async fn handle_clipboard_callback(
    registry: &AgentRegistry,
    database: &Database,
    events: &EventBus,
    agent_id: u32,
    request_id: u32,
    payload: &[u8],
) -> Result<Option<Vec<u8>>, CommandDispatchError> {
    let response =
        decode_response(payload).map_err(|error| CommandDispatchError::InvalidCallbackPayload {
            command_id: CLIPBOARD_COMMAND_ID,
            message: error.to_string(),
        })?;

    persist_clipboard_response(registry, database, events, agent_id, request_id, response).await?;
    Ok(None)
}

/// 把一条已解码的剪切板响应落库并广播。
///
/// BOF 分片重组完成后也要走同一条落库路径，因此对 dispatch 内可见。
pub(super) async fn persist_clipboard_response(
    registry: &AgentRegistry,
    database: &Database,
    events: &EventBus,
    agent_id: u32,
    request_id: u32,
    response: ClipboardResponse,
) -> Result<(), CommandDispatchError> {
    // 任务上下文可能已被清理；`loot_context` 会退回空上下文，
    // `broadcast_and_persist_agent_response` 再用 request_id 补齐 TaskID。
    let context = loot_context(registry, agent_id, request_id).await;
    let kind = status_kind(response.status);
    let message = status_message(response.status);
    // 平台调用失败时，agent 把原因写在 text 里；成功时 text 是读到的正文，
    // 因此统一放进 output，前端和日志都能直接看到。
    let output = response.text;
    info!(
        agent_id,
        request_id,
        status = response.status.to_u8(),
        output_bytes = output.len(),
        "clipboard 回执落库并广播"
    );
    let entry = AgentResponseEntry {
        agent_id,
        command_id: CLIPBOARD_COMMAND_ID,
        request_id,
        kind: kind.to_owned(),
        message: message.to_owned(),
        extra: BTreeMap::new(),
        output,
    };
    broadcast_and_persist_agent_response(database, events, entry, &context).await
}
