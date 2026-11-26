//! SFTP 装配层：把协议实现挂到 [`Core`](super::Core) 上，并给命令层统一错误前缀。
//!
//! 只做三件事：类型再导出、读长度夹取、错误码映射。会话查找、分块上限、
//! 路径校验、超时与 SFTP 状态码翻译全部留在 `smartlink_core::remote::sftp`，
//! 命令层拿到的错误串由本层统一加工，不再各写一份映射。

pub use smartlink_core::remote::sftp::{SFTP_CHUNK_MAX_BYTES, SftpEntry, SftpError, SftpManager};

/// 单次分块读上限（字节）；直接沿用协议层常量，避免两处口径漂移。
pub const MAX_READ_CHUNK_BYTES: u32 = SFTP_CHUNK_MAX_BYTES;

/// 把前端传来的读长度夹进 `1..=MAX_READ_CHUNK_BYTES`。
///
/// 协议层把 `0` 和超上限都判成 `TooLarge`；前端按文件剩余长度分块时可能多传一位，
/// 这里夹一次比让整页读取失败更实用。写方向不做夹取：超限必须显式报错，
/// 静默截断会悄悄丢数据。
pub fn clamp_read_len(len: u32) -> u32 {
    len.clamp(1, MAX_READ_CHUNK_BYTES)
}

/// `SftpError` → 带错误码前缀的一行中文，供 Tauri 命令直接返回前端。
///
/// 协议层只实现 `Display`，没有 `code()`；命令层要稳定前缀让前端分支，
/// 映射表就放在装配层，协议实现保持纯粹。输出形状与仓库既有
/// `INVALID_ARGS: ...` / `DB_ERROR: ...` 一致。
pub fn to_command_error(error: &SftpError) -> String {
    format!("{}: {error}", error_code(error))
}

/// `SftpError` 的稳定错误码：错误码映射只有这一份，命令层与 AI 派发层共用。
fn error_code(error: &SftpError) -> &'static str {
    match error {
        SftpError::Connect(_) => "SFTP_CONNECT_FAILED",
        SftpError::Io(_) => "SFTP_IO_FAILED",
        SftpError::Protocol(_) => "SFTP_PROTOCOL_ERROR",
        SftpError::NotFound(_) => "SFTP_NOT_FOUND",
        SftpError::TooLarge { .. } => "SFTP_TOO_LARGE",
        SftpError::Unsupported(_) => "SFTP_UNSUPPORTED",
        SftpError::NotOpen(_) => "SFTP_NOT_OPEN",
        SftpError::BadPath(_) => "SFTP_BAD_PATH",
    }
}

/// `SftpError` → `ToolError::api`，供 AI 工具派发层直接向上透传；不再拼 `CODE: msg` 字符串。
///
/// 与 `to_command_error` 共用 `error_code`，避免前端与 AI 两条通路出现两套错误码口径。
pub fn to_tool_error(error: &SftpError) -> smartlink_core::ai::types::ToolError {
    smartlink_core::ai::types::ToolError::api(error_code(error), error.to_string())
}
