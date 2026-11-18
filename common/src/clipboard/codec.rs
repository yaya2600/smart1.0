//! 2610 剪切板协议（`CommandClipboard`）的字节编解码。
//!
//! 命令号定义见 `common/src/demon/commands.rs` 的 `CommandClipboard = 2610`；
//! 设计约定见该枚举上的注释：v1 只做纯文本 get/set，单次 ≤256 KiB，
//! Linux 仅 X11，Wayland 返回 `UNSUPPORTED_PLATFORM`，不做自动同步与
//! PRIMARY 选区。
//!
//! # 线上布局（大端）
//!
//! ```text
//! 请求 : [op u8][len u32 BE][utf8 text]     op: 0=Get(len 必须 0), 1=Set
//! 响应: [status u8][len u32 BE][utf8 text]  status: 0=Ok, 1=UnsupportedPlatform,
//!                                                    2=TooLarge, 3=Failed
//! ```
//!
//! 为什么用大端：SmartLink 新增协议统一大端（2600 输入、2590 UDP 头都是），
//! 抓包时多字节字段与十六进制阅读顺序一致，排查长度字段不用反着读。
//!
//! 本模块只做「结构体 ↔ 字节」的纯函数转换与范围校验，不碰 socket、
//! 不碰平台 API，便于 core、Specter（Windows）与 Phantom（Linux）共用同一套单测。

use std::str;

use crate::clipboard::error::ClipboardError;

/// 单次剪切板文本的硬上限，单位字节，取值 256 KiB。
///
/// 出处：`common/src/demon/commands.rs` 的 `CommandClipboard` 注释
/// 「v1 只做纯文本，单次 ≤256 KiB」。超过此值的请求在发送端就要拒绝，
/// 解码端也要再校验一次，避免恶意 agent 把内存打爆。
pub const CLIPBOARD_MAX_BYTES: usize = 256 * 1024;

/// 一个 u8 在线上占用的字节数（op / status）。
const WIRE_U8_BYTES: usize = 1;

/// 一个 u32 在线上占用的字节数（长度字段）。
const WIRE_U32_BYTES: usize = 4;

/// 固定头长度：`tag u8` + `len u32`，单位字节。
pub const CLIPBOARD_HEADER_LEN: usize = WIRE_U8_BYTES + WIRE_U32_BYTES;

/// 请求操作码：读取目标机器剪切板。
pub const CLIPBOARD_OP_GET: u8 = 0;

/// 请求操作码：写入目标机器剪切板。
pub const CLIPBOARD_OP_SET: u8 = 1;

/// 响应状态码：成功。
pub const CLIPBOARD_STATUS_OK: u8 = 0;

/// 响应状态码：当前平台不支持剪切板（如 Linux Wayland / 无 DISPLAY）。
pub const CLIPBOARD_STATUS_UNSUPPORTED_PLATFORM: u8 = 1;

/// 响应状态码：文本超过 [`CLIPBOARD_MAX_BYTES`]。
pub const CLIPBOARD_STATUS_TOO_LARGE: u8 = 2;

/// 响应状态码：平台 API 调用失败，`text` 携带中文原因。
pub const CLIPBOARD_STATUS_FAILED: u8 = 3;

/// 剪切板请求操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardOp {
    /// 读取剪切板：响应 `Ok` 时 `text` 为当前纯文本内容。
    Get,
    /// 写入剪切板：请求的 `text` 为目标内容，响应 `Ok` 时 `text` 为空。
    Set,
}

/// 剪切板响应状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardStatus {
    /// 成功：`Get` 带回文本，`Set` 文本为空。
    Ok,
    /// 当前平台不支持：Linux Wayland、无 `DISPLAY`、非 Windows/Linux 构建。
    UnsupportedPlatform,
    /// 文本超过 256 KiB 上限。
    TooLarge,
    /// 平台 API 调用失败，`text` 为原因说明。
    Failed,
}

impl ClipboardOp {
    /// 转回线上操作码。
    #[must_use]
    pub const fn to_u8(self) -> u8 {
        match self {
            Self::Get => CLIPBOARD_OP_GET,
            Self::Set => CLIPBOARD_OP_SET,
        }
    }
}

impl TryFrom<u8> for ClipboardOp {
    type Error = ClipboardError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            CLIPBOARD_OP_GET => Ok(Self::Get),
            CLIPBOARD_OP_SET => Ok(Self::Set),
            other => Err(ClipboardError::UnknownOp(other)),
        }
    }
}

impl ClipboardStatus {
    /// 转回线上状态码。
    #[must_use]
    pub const fn to_u8(self) -> u8 {
        match self {
            Self::Ok => CLIPBOARD_STATUS_OK,
            Self::UnsupportedPlatform => CLIPBOARD_STATUS_UNSUPPORTED_PLATFORM,
            Self::TooLarge => CLIPBOARD_STATUS_TOO_LARGE,
            Self::Failed => CLIPBOARD_STATUS_FAILED,
        }
    }
}

impl TryFrom<u8> for ClipboardStatus {
    type Error = ClipboardError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            CLIPBOARD_STATUS_OK => Ok(Self::Ok),
            CLIPBOARD_STATUS_UNSUPPORTED_PLATFORM => Ok(Self::UnsupportedPlatform),
            CLIPBOARD_STATUS_TOO_LARGE => Ok(Self::TooLarge),
            CLIPBOARD_STATUS_FAILED => Ok(Self::Failed),
            other => Err(ClipboardError::UnknownStatus(other)),
        }
    }
}

/// 一条剪切板请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardRequest {
    /// 请求操作：`Get` 或 `Set`。
    pub op: ClipboardOp,
    /// `Set` 的目标文本；`Get` 必须为空字符串。
    pub text: String,
}

impl ClipboardRequest {
    /// 构造一条 `Get` 请求（不携带文本）。
    #[must_use]
    pub fn get() -> Self {
        Self { op: ClipboardOp::Get, text: String::new() }
    }

    /// 构造一条 `Set` 请求。
    #[must_use]
    pub fn set(text: impl Into<String>) -> Self {
        Self { op: ClipboardOp::Set, text: text.into() }
    }
}

/// 一条剪切板响应。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardResponse {
    /// 响应状态。
    pub status: ClipboardStatus,
    /// `Get` 成功时的文本；`Failed` 时为原因；其余情况为空。
    pub text: String,
}

impl ClipboardResponse {
    /// 构造成功响应。
    #[must_use]
    pub fn ok(text: impl Into<String>) -> Self {
        Self { status: ClipboardStatus::Ok, text: text.into() }
    }

    /// 构造「平台不支持」响应。
    #[must_use]
    pub fn unsupported_platform() -> Self {
        Self { status: ClipboardStatus::UnsupportedPlatform, text: String::new() }
    }

    /// 构造「文本过大」响应。
    #[must_use]
    pub fn too_large() -> Self {
        Self { status: ClipboardStatus::TooLarge, text: String::new() }
    }

    /// 构造失败响应，`reason` 为中文原因。
    #[must_use]
    pub fn failed(reason: impl Into<String>) -> Self {
        Self { status: ClipboardStatus::Failed, text: reason.into() }
    }
}

/// 把请求编码成 2610 线上字节。
///
/// # 错误
///
/// - `Get` 携带非空文本 → [`ClipboardError::GetWithPayload`]；
/// - 文本超过 [`CLIPBOARD_MAX_BYTES`] → [`ClipboardError::TooLarge`]。
pub fn encode_request(request: &ClipboardRequest) -> Result<Vec<u8>, ClipboardError> {
    if request.op == ClipboardOp::Get && !request.text.is_empty() {
        return Err(ClipboardError::GetWithPayload { bytes: request.text.len() });
    }
    encode_message(request.op.to_u8(), &request.text)
}

/// 解析 2610 请求字节。
pub fn decode_request(bytes: &[u8]) -> Result<ClipboardRequest, ClipboardError> {
    let (op, text) = decode_message(bytes)?;
    let op = ClipboardOp::try_from(op)?;
    if op == ClipboardOp::Get && !text.is_empty() {
        return Err(ClipboardError::GetWithPayload { bytes: text.len() });
    }
    Ok(ClipboardRequest { op, text })
}

/// 把响应编码成 2610 线上字节。
pub fn encode_response(response: &ClipboardResponse) -> Result<Vec<u8>, ClipboardError> {
    encode_message(response.status.to_u8(), &response.text)
}

/// 解析 2610 响应字节。
pub fn decode_response(bytes: &[u8]) -> Result<ClipboardResponse, ClipboardError> {
    let (status, text) = decode_message(bytes)?;
    Ok(ClipboardResponse { status: ClipboardStatus::try_from(status)?, text })
}

/// 请求与响应共用的编码：`[tag u8][len u32 BE][utf8 text]`。
fn encode_message(tag: u8, text: &str) -> Result<Vec<u8>, ClipboardError> {
    let len = text.len();
    if len > CLIPBOARD_MAX_BYTES {
        return Err(ClipboardError::TooLarge { len, max: CLIPBOARD_MAX_BYTES });
    }
    // 预留固定头 + 文本的空间，避免逐字节扩容。
    let mut out = Vec::with_capacity(CLIPBOARD_HEADER_LEN + len);
    out.push(tag);
    out.extend_from_slice(&u32::try_from(len).unwrap_or(u32::MAX).to_be_bytes());
    out.extend_from_slice(text.as_bytes());
    Ok(out)
}

/// 请求与响应共用的解码，返回 `(tag, text)`。
fn decode_message(bytes: &[u8]) -> Result<(u8, String), ClipboardError> {
    if bytes.len() < CLIPBOARD_HEADER_LEN {
        return Err(ClipboardError::TooShort { needed: CLIPBOARD_HEADER_LEN, actual: bytes.len() });
    }
    let tag = bytes[0];
    let declared = u32::from_be_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
    let declared = usize::try_from(declared).unwrap_or(usize::MAX);
    if declared > CLIPBOARD_MAX_BYTES {
        return Err(ClipboardError::TooLarge { len: declared, max: CLIPBOARD_MAX_BYTES });
    }
    let body = &bytes[CLIPBOARD_HEADER_LEN..];
    if declared != body.len() {
        return Err(ClipboardError::LengthMismatch { declared, actual: body.len() });
    }
    let text = str::from_utf8(body)
        .map_err(|error| ClipboardError::InvalidUtf8 { message: error.to_string() })?;
    Ok((tag, text.to_owned()))
}
