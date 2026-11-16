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

/// 空载荷错误文案：前缀与 core 侧 `ToolError::InvalidArgs` 的展示形式一致，
/// 前端可以按同一套规则把「参数错」与「通信失败」分开提示。
const ERROR_EMPTY_CONTENT: &str = "INVALID_ARGS: 上传内容为空";

/// 上传前的唯一前置判定：载荷是否为空白。
///
/// 只挡空串 / 纯空白（前端空选文件、读取失败后把空串传下来）。
/// 内容解码与 base64 语法校验仍留在 core，命令层不重复实现协议规则。
fn ensure_content_present(content_base64: &str) -> Result<(), String> {
    if content_base64.trim().is_empty() {
        return Err(ERROR_EMPTY_CONTENT.to_owned());
    }
    Ok(())
}

/// 向 agent 上传文件。
///
/// `content_base64` 是文件原文的标准 base64。空白载荷在命令层直接拒绝：
/// 传下去只会让 agent 落一个 0 字节文件，事后排查成本更高。
#[tauri::command]
pub async fn agent_upload(
    state: State<'_, Arc<Core>>,
    agent_id: String,
    remote_path: String,
    content_base64: String,
) -> Result<Value, String> {
    ensure_content_present(&content_base64)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_content_is_rejected_before_dispatch() {
        // 空串、空格、换行缩进三种空白形态都必须被挡住。
        for blank in ["", "   ", "\r\n\t "] {
            let err = ensure_content_present(blank).expect_err("空白载荷必须被拒绝");
            assert_eq!(err, ERROR_EMPTY_CONTENT);
        }
    }

    #[test]
    fn non_empty_content_passes_precheck() {
        // 只要有一个可见字符就放行；base64 语法校验不属于命令层。
        assert!(ensure_content_present("QQ==").is_ok());
        assert!(ensure_content_present("not-base64-but-nonempty").is_ok());
    }
}
