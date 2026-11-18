//! 2610 剪切板协议的公共错误类型。
//!
//! 错误只描述「本端数据不合法」或「调用参数越界」，不覆盖网络错误：
//! 2610 走 TCP 命令通道，收发失败由命令通道自己的错误类型表达。
//!
//! 设计原则：**不静默截断、不猜测未知取值**。解码端遇到未知 op / status、
//! 长度字段与实际字节数不一致、文本非法 UTF-8 时直接报错，让上层把整条
//! 请求判为协议错误，而不是把坏数据当成空字符串写进目标机器的剪切板。

use thiserror::Error;

/// 2610 剪切板协议在构造、编码、解码阶段的错误。
///
/// 所有变体都是确定性错误：同样的输入必然得到同样的错误，便于单测断言，
/// 也便于 agent 侧把错误码映射成审计日志里的固定分类。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ClipboardError {
    /// 字节数连固定头（`tag u8` + `len u32`）都不够。
    #[error("clipboard message too short: need at least {needed} bytes, got {actual}")]
    TooShort {
        /// 解析该结构至少需要的字节数。
        needed: usize,
        /// 调用方实际传入的字节数。
        actual: usize,
    },
    /// 长度字段声明的文本字节数超过协议硬上限。
    #[error("clipboard text is {len} bytes, limit is {max}")]
    TooLarge {
        /// 实际声明的文本字节数。
        len: usize,
        /// 协议允许的上限，见 [`crate::clipboard::codec::CLIPBOARD_MAX_BYTES`]。
        max: usize,
    },
    /// 长度字段与实际剩余字节数不一致。
    ///
    /// 这通常意味着发送端和接收端的协议版本不一致，或者 TCP 流被拼接错位；
    /// 继续解析会把下一条消息当成文本，因此必须拒绝。
    #[error("clipboard length mismatch: declared {declared} bytes, got {actual}")]
    LengthMismatch {
        /// 长度字段声明的字节数。
        declared: usize,
        /// 实际剩余字节数。
        actual: usize,
    },
    /// 未知的请求操作码。
    #[error("unknown clipboard op: {0}")]
    UnknownOp(u8),
    /// 未知的响应状态码。
    #[error("unknown clipboard status: {0}")]
    UnknownStatus(u8),
    /// `Get` 请求携带了非零长度文本。
    ///
    /// v1 规定 `Get` 的 `len` 必须为 0；带文本的 `Get` 没有语义，必须拒绝。
    #[error("clipboard get request must not carry {bytes} bytes of text")]
    GetWithPayload {
        /// 实际携带的文本字节数。
        bytes: usize,
    },
    /// 文本不是合法 UTF-8。
    #[error("clipboard text is not valid utf-8: {message}")]
    InvalidUtf8 {
        /// 底层 `Utf8Error` 的文本形式，保留具体出错字节位置。
        message: String,
    },
}
