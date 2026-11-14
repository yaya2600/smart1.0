//! 文件传输命令：向 agent 上传 / 从 agent 下载。
//!
//! 上传把本地文件内容以 base64 交给 core（Demon wire 协议本就按 base64 传），
//! 下载返回任务号与落库位置，由前端轮询或由 AI 工具走 loot 通道读取。
//! 参数名与前端 `master/src/pages/files/transferTransport.ts` 锁定：
//! `agentId` / `remotePath` / `contentBase64`（Tauri 自动把 Rust 形参
//! `agent_id` 映射成 camelCase 键）。

use std::sync::Arc;

use serde_json::Value;
use smartlink_app::Core;
use smartlink_core::ai::tools::runtime::CoreCommand;
use tauri::State;

use super::{dispatcher, to_command_error};

/// 向 agent 上传文件。
///
/// `content_base64` 是文件原文的标准 base64；解码失败由 core 侧报
/// `INVALID_ARGS`，本层不做第二次校验。
#[tauri::command]
pub async fn agent_upload(
    state: State<'_, Arc<Core>>,
    agent_id: String,
    remote_path: String,
    content_base64: String,
) -> Result<Value, String> {
    let dispatch = dispatcher(state.inner());
    dispatch
        .dispatch(CoreCommand::AgentUpload { agent_id, remote_path, content_base64 })
        .await
        .map_err(to_command_error)
}

/// 从 agent 下载文件。
///
/// 返回体含 `task_id` 与传输记录；真正的文件字节随后落进 loot 存储。
#[tauri::command]
pub async fn agent_download(
    state: State<'_, Arc<Core>>,
    agent_id: String,
    remote_path: String,
) -> Result<Value, String> {
    let dispatch = dispatcher(state.inner());
    dispatch
        .dispatch(CoreCommand::AgentDownload { agent_id, remote_path })
        .await
        .map_err(to_command_error)
}
