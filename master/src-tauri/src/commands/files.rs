//! 文件传输命令：向 agent 上传本地文件 / 从 agent 下载。
//!
//! 上传由前端传入本地路径与远端路径，本层经白名单校验后直接读盘取原始字节，
//! 再交给 `Core::upload_agent_bytes` 拆块入队（零 Base64、文件字节不经过 WebView）；
//! 下载返回任务号，完成后由 `loot_save_to_dir` 直接进程内落盘。

use std::sync::Arc;

use serde_json::Value;
use smartlink_app::Core;
use smartlink_core::ai::tools::runtime::CoreCommand;
use tauri::{AppHandle, State};

use super::{dispatcher, to_command_error};

/// 空本地路径错误文案。
const ERROR_EMPTY_LOCAL_PATH: &str = "INVALID_ARGS: 本地文件路径不能为空";
/// 空远端路径错误文案。
const ERROR_EMPTY_REMOTE_PATH: &str = "INVALID_ARGS: 远端文件路径不能为空";

/// 校验上传路径参数非空。
fn ensure_paths_present(local_path: &str, remote_path: &str) -> Result<(), String> {
    if local_path.trim().is_empty() {
        return Err(ERROR_EMPTY_LOCAL_PATH.to_owned());
    }
    if remote_path.trim().is_empty() {
        return Err(ERROR_EMPTY_REMOTE_PATH.to_owned());
    }
    Ok(())
}

/// 向 agent 上传本地文件（Rust 进程内直接读盘并按原始字节分块入队，零 Base64）。
#[tauri::command]
pub async fn agent_upload_file(
    app: AppHandle,
    state: State<'_, Arc<Core>>,
    agent_id: String,
    local_path: String,
    remote_path: String,
) -> Result<Value, String> {
    ensure_paths_present(&local_path, &remote_path)?;
    let bytes = crate::local_fs::read_allowed_file_bytes(app, local_path).await?;
    if bytes.is_empty() {
        return Err("INVALID_ARGS: 上传文件为空".to_owned());
    }
    state.upload_agent_bytes(&agent_id, &remote_path, &bytes).await.map_err(to_command_error)
}

/// 取消指定 agent 队列中尚未派发的文件上传分块任务。
#[tauri::command]
pub async fn agent_upload_cancel(
    state: State<'_, Arc<Core>>,
    agent_id: String,
    task_id: String,
) -> Result<Value, String> {
    let removed = state.cancel_agent_task(&agent_id, &task_id).await.map_err(to_command_error)?;
    Ok(serde_json::json!({ "cancelled": true, "removedJobs": removed }))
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
    fn blank_paths_are_rejected_before_io() {
        for blank in ["", "   ", "\r\n\t "] {
            assert_eq!(
                ensure_paths_present(blank, "/tmp/a").expect_err("空本地路径应被拒绝"),
                ERROR_EMPTY_LOCAL_PATH
            );
            assert_eq!(
                ensure_paths_present("C:/a.bin", blank).expect_err("空远端路径应被拒绝"),
                ERROR_EMPTY_REMOTE_PATH
            );
        }
    }

    #[test]
    fn non_empty_paths_pass_precheck() {
        assert!(ensure_paths_present("C:/a.bin", "/tmp/a.bin").is_ok());
    }
}
