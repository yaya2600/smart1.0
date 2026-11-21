//! 进程自检命令：运行状态、数据目录与路径的只读快照。
//!
//! v2 单进程后不再有 `/api/v1/health` 与系统信息相关的 HTTP 接口，前端改为
//! 直调 `Arc<Core>`。dispatch 层 `status` / `paths` 返回的 JSON 字段与旧接口
//! 同形，页面解析逻辑不需要改动。
//!
//! 本层只做参数折叠：三条命令都不接受参数，因此不读 `params`，业务取材
//! （agent 计数、listener 状态、数据库探测、屏幕 UDP 端点、数据库与日志
//! 目录）全部留在 `smartlink-app` 的 dispatch 层。

use std::sync::Arc;

use serde_json::{Map, Value};
use smartlink_app::Core;
use tauri::State;

use super::{dispatcher, session_command, to_command_error};

/// 会话命令名：进程运行状态（等价旧 `GET /api/v1/health`）。
const SESSION_STATUS: &str = "status";
/// 会话命令名：进程路径与存储快照，供系统信息页展示。
const SESSION_PATHS: &str = "paths";

/// 读取进程运行状态。
///
/// 返回体字段：`status` / `uptime_secs` / `agents` / `listeners` / `database` /
/// `subsystem_errors` / `screen_udp_port` / `screen_udp_host`，与前端
/// `ApiHealth`（`master/src/lib/sessionMapper.ts`）保持一致。
#[tauri::command]
pub async fn server_health(state: State<'_, Arc<Core>>) -> Result<Value, String> {
    let dispatch = dispatcher(state.inner());
    let command = session_command(SESSION_STATUS, Map::new());
    dispatch.dispatch(command).await.map_err(to_command_error)
}

/// 读取进程路径与存储快照。
///
/// 返回体字段：`data_dir` / `database_path` / `database_size_bytes` /
/// `loot_dir` / `logs_dir`。路径均为启动期装配的原始字符串；
/// `database_size_bytes` 取不到文件时为 null，`logs_dir` 推导失败时同样为
/// null，前端统一显示占位符而不是把「未知」说成 0。
#[tauri::command]
pub async fn server_paths(state: State<'_, Arc<Core>>) -> Result<Value, String> {
    let dispatch = dispatcher(state.inner());
    let command = session_command(SESSION_PATHS, Map::new());
    dispatch.dispatch(command).await.map_err(to_command_error)
}

/// 在系统文件管理器里打开数据目录。
///
/// 前端不传参数：目录来自启动期装配的 `Core.data_dir`，因此不存在
/// 「前端指定任意路径 → 本机打开」的旁路。失败只回报一句中文，不把
/// `std::io::Error` 的英文细节抛给界面。
#[tauri::command]
pub async fn server_reveal_data(state: State<'_, Arc<Core>>) -> Result<(), String> {
    let directory = absolute_data_directory(&state.inner().data_dir);
    open_directory(&directory)
}

/// 把启动期记录的数据目录补成绝对路径。
///
/// `data_dir` 默认是相对路径 `data`，文件管理器按自己的当前目录解析会定位
/// 失败，所以这里先按进程当前目录拼成绝对路径；取不到当前目录时退回原值，
/// 让下一层报出可读错误。
fn absolute_data_directory(path: &str) -> std::path::PathBuf {
    let raw = std::path::Path::new(path);
    if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        std::env::current_dir().map_or_else(|_| raw.to_path_buf(), |dir| dir.join(raw))
    }
}

/// 用系统自带入口打开目录，不额外引第三方 opener 插件。
///
/// Windows 用 `explorer`，macOS 用 `open`，其余 Unix 用 `xdg-open`；
/// `explorer` 打开目录成功时退出码仍是 1，所以只 `spawn` 不 `wait`。
fn open_directory(directory: &std::path::Path) -> Result<(), String> {
    let program = if cfg!(target_os = "windows") {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    std::process::Command::new(program)
        .arg(directory)
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("无法打开目录 {}：{error}", directory.display()))
}

/// 两条自检命令共用的会话命令名，仅用于单测固定与 dispatch 层的契约。
#[cfg(test)]
fn command_names() -> [&'static str; 2] {
    [SESSION_STATUS, SESSION_PATHS]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_names_match_dispatch_layer() {
        // 名字写错时前端只会收到 "NOT_FOUND: 未知会话命令"，排查成本很高，
        // 所以把两个名字钉在单测里。
        assert_eq!(command_names(), ["status", "paths"]);
    }
}
