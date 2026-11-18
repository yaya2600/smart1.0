//! 2610 剪切板通道（`CommandClipboard`）的公共协议层。
//!
//! 命令号定义见 `common/src/demon/commands.rs` 的 `CommandClipboard = 2610`。
//! core、master 前端、Specter（Windows）与 Phantom（Linux）共用本模块，
//! 保证三端对同一段字节的理解完全一致。
//!
//! # v1 范围（刻意收窄）
//!
//! - 只做**纯文本** `Get` / `Set`，不碰图片、HTML、RTF、文件列表；
//! - 单次文本 ≤ [`codec::CLIPBOARD_MAX_BYTES`]（256 KiB），超限在发送端拒绝、
//!   在接收端再校验一次；
//! - Linux 只支持 X11（XWayland 可用）；Wayland 原生会话或无 `DISPLAY` 时
//!   统一返回 [`codec::ClipboardStatus::UnsupportedPlatform`]；
//! - **不做自动同步**、不监听内容变化、不碰 PRIMARY 选区，每次操作都是一次
//!   独立的请求/响应，避免在目标机上长期驻留钩子。
//!
//! 因此「复制粘贴文件」不属于 v1：文件传输走既有的 4.10 / 9.9 通道，
//! 剪切板只承载文本。
//!
//! # 分层
//!
//! - [`codec`]：`ClipboardRequest` / `ClipboardResponse` 与线上字节的严格编解码；
//! - [`error`]：以上各层共用的 [`ClipboardError`]。
//!
//! 本模块不依赖任何平台 API，也不做 socket 收发；真正的 `OpenClipboard` /
//! X11 selection 调用留在各自 agent 内。

pub mod codec;
pub mod error;

pub use codec::{
    CLIPBOARD_HEADER_LEN, CLIPBOARD_MAX_BYTES, CLIPBOARD_OP_GET, CLIPBOARD_OP_SET,
    CLIPBOARD_STATUS_FAILED, CLIPBOARD_STATUS_OK, CLIPBOARD_STATUS_TOO_LARGE,
    CLIPBOARD_STATUS_UNSUPPORTED_PLATFORM, ClipboardOp, ClipboardRequest, ClipboardResponse,
    ClipboardStatus, decode_request, decode_response, encode_request, encode_response,
};
pub use error::ClipboardError;

#[cfg(test)]
mod tests;
