//! 进程自检命令：运行状态、profile 与路径的只读快照。
//!
//! v2 单进程后不再有 `/api/v1/health`、`/api/v1/profile` 与系统信息相关的
//! HTTP 接口，前端改为直调 `Arc<Core>`。dispatch 层 `status` / `profile` /
//! `paths` 返回的 JSON 字段与旧接口完全同形，页面解析逻辑不需要改动。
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
/// 会话命令名：生效中的 profile 回显（等价旧 `GET /api/v1/profile`）。
const SESSION_PROFILE: &str = "profile";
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

/// 读取生效中的 profile 快照。
///
/// 只回显非敏感字段：profile 路径、绑定地址与端口、HTTP listener 摘要、
/// Demon 默认参数；密钥类字段本来就不在 `core.cfg` 的这几个结构里。
#[tauri::command]
pub async fn server_profile(state: State<'_, Arc<Core>>) -> Result<Value, String> {
    let dispatch = dispatcher(state.inner());
    let command = session_command(SESSION_PROFILE, Map::new());
    dispatch.dispatch(command).await.map_err(to_command_error)
}

/// 读取进程路径与存储快照。
///
/// 返回体字段：`profile_path` / `database_path` / `database_size_bytes` /
/// `loot_dir` / `logs_dir`。路径均为启动期装配的原始字符串；
/// `database_size_bytes` 取不到文件时为 null，`logs_dir` 推导失败时同样为
/// null，前端统一显示占位符而不是把「未知」说成 0。
#[tauri::command]
pub async fn server_paths(state: State<'_, Arc<Core>>) -> Result<Value, String> {
    let dispatch = dispatcher(state.inner());
    let command = session_command(SESSION_PATHS, Map::new());
    dispatch.dispatch(command).await.map_err(to_command_error)
}

/// 在系统文件管理器里打开 profile 所在目录。
///
/// 前端不传参数：目录由启动期装配的 `Core.profile_path` 推导，因此不存在
/// 「前端指定任意路径 → 本机打开」的旁路。失败只回报一句中文，不把
/// `std::io::Error` 的英文细节抛给界面。
#[tauri::command]
pub async fn server_reveal_profile(state: State<'_, Arc<Core>>) -> Result<(), String> {
    let directory = profile_directory(&state.inner().profile_path);
    open_directory(&directory)
}

/// 由 profile 路径推导出「所在目录」。
///
/// 启动期装配可能保留相对路径原样字符串，而文件管理器按自己的当前目录解析，
/// 直接丢过去会定位失败，所以这里先按进程当前目录补成绝对路径。
fn profile_directory(path: &str) -> std::path::PathBuf {
    let raw = std::path::Path::new(path);
    let absolute = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        // 取不到当前目录属于极端环境问题，退回原始路径，让下一层报出可读错误。
        std::env::current_dir().map_or_else(|_| raw.to_path_buf(), |dir| dir.join(raw))
    };
    absolute.parent().map_or_else(|| absolute.clone(), std::path::Path::to_path_buf)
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

/// 三条自检命令共用的会话命令名，仅用于单测固定与 dispatch 层的契约。
#[cfg(test)]
fn command_names() -> [&'static str; 3] {
    [SESSION_STATUS, SESSION_PROFILE, SESSION_PATHS]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_names_match_dispatch_layer() {
        // 名字写错时前端只会收到 "NOT_FOUND: 未知会话命令"，排查成本很高，
        // 所以把三个名字钉在单测里。
        assert_eq!(command_names(), ["status", "profile", "paths"]);
    }
}
