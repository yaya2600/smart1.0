//! RDP 传输层错误：稳定错误码 + 中文原因。
//!
//! 错误码是给上层（Tauri 命令 / AI 工具）分支用的稳定字符串，
//! 中文原因只给日志与界面看；两者都不随版本随手改。

use std::fmt;

/// TCP 建连、DNS 解析或本地 socket 设置失败。
pub const RDP_CONNECT_FAILED: &str = "RDP_CONNECT_FAILED";
/// TLS 升级失败（握手、证书读取或服务端公钥提取失败）。
pub const RDP_TLS_FAILED: &str = "RDP_TLS_FAILED";
/// RDP 协商 / 激活序列失败，或服务端要求重定向而本机不支持。
pub const RDP_NEGOTIATION_FAILED: &str = "RDP_NEGOTIATION_FAILED";
/// socket 读写失败（非对端正常关闭）。
pub const RDP_IO_ERROR: &str = "RDP_IO_ERROR";
/// 协议层错误：PDU 解码失败、状态机不接受当前消息。
pub const RDP_PROTOCOL_ERROR: &str = "RDP_PROTOCOL_ERROR";
/// 连接已关闭：对端断开、本地主动关闭或服务端发起注销。
pub const RDP_CLOSED: &str = "RDP_CLOSED";
/// 键鼠事件编码或发送失败。
pub const RDP_INPUT_FAILED: &str = "RDP_INPUT_FAILED";

/// RDP 传输层错误：稳定错误码 + 中文原因。
#[derive(Debug)]
pub struct RdpError {
    /// 稳定错误码，上层按它分支。
    code: &'static str,
    /// 给日志和界面看的中文原因。
    message: String,
}

impl RdpError {
    /// 唯一构造入口；错误码只允许用本文件定义的七个常量。
    pub(crate) fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }

    /// 稳定错误码，用于上层匹配。
    pub fn code(&self) -> &'static str {
        self.code
    }

    /// 面向日志与界面的中文原因（不含重复错误码前缀）。
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for RdpError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for RdpError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_has_code_and_reason() {
        let error = RdpError::new(RDP_CLOSED, "对端已关闭连接");
        assert_eq!(error.code(), "RDP_CLOSED");
        assert_eq!(error.to_string(), "RDP_CLOSED: 对端已关闭连接");
    }

    #[test]
    fn all_error_codes_are_distinct_and_stable() {
        let codes = [
            RDP_CONNECT_FAILED,
            RDP_TLS_FAILED,
            RDP_NEGOTIATION_FAILED,
            RDP_IO_ERROR,
            RDP_PROTOCOL_ERROR,
            RDP_CLOSED,
            RDP_INPUT_FAILED,
        ];
        for (index, code) in codes.iter().enumerate() {
            assert!(code.starts_with("RDP_"), "错误码必须以 RDP_ 开头：{code}");
            assert_eq!(RdpError::new(code, "x").code(), *code);
            assert!(!codes[..index].contains(code), "错误码不允许重复：{code}");
        }
    }
}
