//! 单进程命令层：Tauri `invoke` 直调 `Arc<Core>`，中间没有 HTTP / WebSocket。
//!
//! 每个子模块只负责一件固定的事：把前端传入的 camelCase 参数折叠成
//! [`CoreCommand`]，交给 `smartlink-app` 里已经实现的 [`CoreDispatch`]，
//! 再把 [`ToolError`] 转成前端能直接显示的一句中文。
//!
//! 约束（与 PLAN §11.2 一致）：
//! - 命令签名统一 `State<'_, Arc<Core>>`，不用 `FromRef`，避免再引入一层状态拆分；
//! - 业务判定、协议封包、数据库读写全部留在 app / core，本层不复制规则；
//! - 每个文件 ≤300 非空行，一个文件一个业务域。

pub mod agents;
pub mod ai;
pub mod ai_budget;
pub mod ai_providers;
pub mod ai_settings;
pub mod files;
pub mod knowledge;
pub mod listeners;
pub mod logs;
pub mod loot;
pub mod loot_ops;
pub mod mcp;
pub mod memory;
pub mod payload_files;
pub mod payloads;
pub mod remote;
pub mod remote_pointer;
pub mod remote_session;
pub mod remote_sftp;
pub mod screen;
pub mod server;
pub mod skills;
pub mod sockets;
pub mod system_clipboard;

use std::sync::Arc;

use serde_json::{Map, Value};
use smartlink_app::Core;
use smartlink_core::ai::tools::runtime::{CoreCommand, CoreDispatch};
use smartlink_core::ai::types::ToolError;

/// 把 Tauri 管理的 `Arc<Core>` 提升成命令层使用的 trait object。
///
/// 命令体只依赖 [`CoreDispatch`] 的 `Value` / [`ToolError`] 契约，
/// 不接触数据库、listener 与屏幕中继的具体类型。
pub(super) fn dispatcher(core: &Arc<Core>) -> Arc<dyn CoreDispatch> {
    // 先拿到具体类型的克隆，再做 unsize 强转；直接对 &Arc<Core> 调 clone
    // 会被推断成 &Arc<dyn CoreDispatch>，类型对不上。
    let handle: Arc<Core> = Arc::clone(core);
    handle
}

/// 组装一条会话命令；参数统一放在 JSON 对象里。
///
/// 放在公共位置是因为 payload / server / loot 域都要用同一种信封；各业务模块不再
/// 各自实现一份，避免参数结构出现细微差异。
pub(super) fn session_command(name: &str, params: Map<String, Value>) -> CoreCommand {
    CoreCommand::SessionCommand { command: name.to_owned(), params: Value::Object(params) }
}

/// `ToolError` → 前端可读字符串（形如 `INVALID_ARGS: 缺少 agentId`）。
///
/// Tauri 命令的 `Err` 会原样落到前端 `invoke` 的 reject 里，
/// 保留错误码前缀便于页面区分「参数错」与「业务失败」。
pub(super) fn to_command_error(error: ToolError) -> String {
    error.to_string()
}
