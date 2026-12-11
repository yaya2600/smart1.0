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

/// 读取 Tauri 2 原始二进制 IPC 请求的必填 ASCII 请求头文本。
pub(super) fn required_header_str<'a>(
    headers: &'a tauri::http::HeaderMap,
    name: &str,
) -> Result<&'a str, String> {
    headers
        .get(name)
        .ok_or_else(|| format!("INVALID_ARGS: 缺少请求头 {name}"))?
        .to_str()
        .map_err(|error| format!("INVALID_ARGS: 请求头 {name} 不是合法 ASCII：{error}"))
}

/// 读取必填 `u64` 请求头。
pub(super) fn parse_header_u64(
    headers: &tauri::http::HeaderMap,
    name: &str,
) -> Result<u64, String> {
    let raw = required_header_str(headers, name)?;
    raw.trim()
        .parse::<u64>()
        .map_err(|error| format!("INVALID_ARGS: 请求头 {name} 不是合法整数 `{raw}`：{error}"))
}

/// 解码前端 `encodeURIComponent` 产出的百分号编码 UTF-8 文本。
pub(super) fn percent_decode_utf8(encoded: &str) -> Result<String, String> {
    let bytes = encoded.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return Err("INVALID_ARGS: 请求头百分号编码不完整".to_owned());
            }
            let hi = hex_nibble(bytes[index + 1])
                .ok_or_else(|| "INVALID_ARGS: 请求头包含非法百分号转义".to_owned())?;
            let lo = hex_nibble(bytes[index + 2])
                .ok_or_else(|| "INVALID_ARGS: 请求头包含非法百分号转义".to_owned())?;
            out.push((hi << 4) | lo);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).map_err(|error| format!("INVALID_ARGS: 请求头不是合法 UTF-8：{error}"))
}

/// 十六进制单字符转半字节数值。
fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
