//! 工具调用统一错误类型：稳定错误码 + 中文说明。

/// 工具等待结果超时的稳定错误码。
///
/// 上层据此判断这次失败是否值得重试：超时说明目标侧没有在出结果，
/// 换命令重试只会继续烧预算，需要直接终止本轮。
pub const TOOL_ERROR_CODE_TIMEOUT: &str = "TIMEOUT";

/// 工具调用失败。
///
/// `code` 是稳定的机器可读错误码（`INVALID_ARGS`、`NOT_FOUND`、`API_ERROR`…），
/// `message` 是给人看的中文说明。上层直接把失败映射成明确错误回包。
#[derive(Debug, Clone)]
pub struct ToolError {
    /// 稳定错误码。
    pub code: String,
    /// 中文说明。
    pub message: String,
}

impl ToolError {
    /// 构造任意错误。
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into() }
    }

    /// 参数不合法。
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new("INVALID_ARGS", message)
    }

    /// 目标不存在。
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new("NOT_FOUND", message)
    }

    /// teamserver 内部接口返回失败。
    pub fn api(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(code, message)
    }

    /// 等待结果超时。
    pub fn timeout(message: impl Into<String>) -> Self {
        Self::new(TOOL_ERROR_CODE_TIMEOUT, message)
    }
}

impl std::fmt::Display for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ToolError {}
