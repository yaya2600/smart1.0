//! 稳定错误码与工具错误类型。
//!
//! 错误码是全系统共享的机器可读契约：MCP 客户端、master 面板和
//! `red-cell-cli` 都按错误码分支，不依赖人类可读文本。改字符串等于改协议，
//! 必须同步 `docs/AI-OPERATOR-PLAN.md` §4.6。

use serde_json::{Value, json};

/// 工具层错误码。
///
/// 取值与 `docs/AI-OPERATOR-PLAN.md` §4.6 一一对应；M0 只读工具实际只会
/// 产生前七种，其余为 M1+ 的写操作预留，提前占位避免后续改协议。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    /// API key 或会话无效，或角色不足以访问该资源（HTTP 401/403）。
    AuthFailure,
    /// 请求的目标不存在：agent、审计项等（HTTP 404）。
    NotFound,
    /// 参数校验失败：缺少必填项、类型不符、范围越界、未知参数（HTTP 400/422）。
    InvalidArgs,
    /// 与团队服务器当前状态冲突，例如监听器已在运行、名字已被占用（HTTP 409）。
    ///
    /// 这类错误说明请求**没有被执行**，不能按“结果未知”处理，否则会白白
    /// 消耗一次性审批 token。
    Conflict,
    /// teamserver 内部错误或返回了无法解析的响应（HTTP 5xx）。
    ServerError,
    /// 连不上 teamserver：DNS 失败、连接被拒绝、网络不可达。
    Unreachable,
    /// 请求超过配置的超时时间。
    Timeout,
    /// 被 teamserver 限流（HTTP 429）。
    RateLimited,
    /// 写操作需要人工审批（M1 起使用）。
    ApprovalRequired,
    /// 人工拒绝了审批请求（M1 起使用）。
    ApprovalDenied,
    /// 审批 token 已过期（M1 起使用）。
    ApprovalExpired,
    /// 策略禁止该调用，即使有人工审批也不放行。
    PolicyDenied,
    /// 结果句柄已过期，无法再读取（M1 起 `result_read` 使用）。
    ResultExpired,
    /// 结果文件 SHA-256 校验失败：内容被篡改或损坏（M1 起 `result_read` 使用）。
    ResultCorrupt,
    /// 用户取消了本次运行（M3 起使用）。
    Cancelled,
    /// 当前版本不支持该能力。
    Unsupported,
}

impl ErrorCode {
    /// 返回协议里的字符串形式（大写蛇形）。
    ///
    /// 这是**唯一**的错误码字符串来源，序列化与日志都必须走这里，
    /// 避免枚举名和线上字符串各写一份而漂移。
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::AuthFailure => "AUTH_FAILURE",
            Self::NotFound => "NOT_FOUND",
            Self::InvalidArgs => "INVALID_ARGS",
            Self::Conflict => "CONFLICT",
            Self::ServerError => "SERVER_ERROR",
            Self::Unreachable => "UNREACHABLE",
            Self::Timeout => "TIMEOUT",
            Self::RateLimited => "RATE_LIMITED",
            Self::ApprovalRequired => "APPROVAL_REQUIRED",
            Self::ApprovalDenied => "APPROVAL_DENIED",
            Self::ApprovalExpired => "APPROVAL_EXPIRED",
            Self::PolicyDenied => "POLICY_DENIED",
            Self::ResultExpired => "RESULT_EXPIRED",
            Self::ResultCorrupt => "RESULT_CORRUPT",
            Self::Cancelled => "CANCELLED",
            Self::Unsupported => "UNSUPPORTED",
        }
    }

    /// 该错误是否值得原样重试。
    ///
    /// M0 的工具全部只读，重试不会产生副作用，因此超时也标为可重试；
    /// 鉴权、参数、策略类错误重试一万次也不会变好，一律不可重试。
    #[must_use]
    pub const fn is_retryable(&self) -> bool {
        match self {
            Self::ServerError | Self::Unreachable | Self::Timeout | Self::RateLimited => true,
            Self::AuthFailure
            | Self::NotFound
            | Self::InvalidArgs
            | Self::Conflict
            | Self::ApprovalRequired
            | Self::ApprovalDenied
            | Self::ApprovalExpired
            | Self::PolicyDenied
            | Self::ResultExpired
            | Self::ResultCorrupt
            | Self::Cancelled
            | Self::Unsupported => false,
        }
    }
}

impl serde::Serialize for ErrorCode {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

/// 工具调用失败时向上层返回的错误。
///
/// 只承载“调用失败”这一件事：错误码、人类可读说明、是否可重试、
/// 以及限流场景下服务端给的等待秒数。审批相关字段等 M1 再扩展。
#[derive(Debug, Clone, thiserror::Error)]
#[error("{}: {message}", code.as_str())]
pub struct ToolError {
    /// 稳定错误码，决定调用方如何分支。
    pub code: ErrorCode,
    /// 人类可读说明。面向操作员与模型，不参与程序判断。
    pub message: String,
    /// 是否值得重试。默认由 [`ErrorCode::is_retryable`] 推导。
    pub retryable: bool,
    /// 限流时服务端要求的等待秒数（来自 `Retry-After`），没有则为 `None`。
    pub retry_after_secs: Option<u64>,
    /// 需要人工审批时返回的审批记录主键；模型带 `consent_token` 重试时使用。
    pub approval_id: Option<String>,
    /// 审批记录的过期时间（RFC3339）。只在 `APPROVAL_REQUIRED` 场景出现。
    pub expires_at: Option<String>,
    /// 本次调用的规范化参数哈希。人类审批时需要核对，模型原样重试时用于绑定。
    pub args_sha256: Option<String>,
}

impl ToolError {
    /// 按错误码构造，`retryable` 自动取该错误码的默认值。
    #[must_use]
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            retryable: code.is_retryable(),
            retry_after_secs: None,
            approval_id: None,
            expires_at: None,
            args_sha256: None,
        }
    }

    /// 参数校验失败的快捷构造。
    #[must_use]
    pub fn invalid_args(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidArgs, message)
    }

    /// teamserver 返回 5xx 或响应无法解析时的快捷构造。
    #[must_use]
    pub fn server_error(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::ServerError, message)
    }

    /// 追加限流等待时间。带 `Retry-After` 的 429 一定能重试。
    #[must_use]
    pub fn with_retry_after(mut self, seconds: u64) -> Self {
        self.retry_after_secs = Some(seconds);
        self.retryable = true;
        self
    }

    /// 追加审批信息。审批类错误永远不可自动重试。
    #[must_use]
    pub fn with_approval(
        mut self,
        approval_id: impl Into<String>,
        expires_at: impl Into<String>,
        args_sha256: impl Into<String>,
    ) -> Self {
        self.approval_id = Some(approval_id.into());
        self.expires_at = Some(expires_at.into());
        self.args_sha256 = Some(args_sha256.into());
        self.retryable = false;
        self
    }

    /// 渲染成信封里的 `error` 对象。
    ///
    /// `retry_after_secs` 只在有值时出现，避免客户端把 `null` 当成 0。
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut object = json!({
            "code": self.code.as_str(),
            "message": self.message,
            "retryable": self.retryable,
        });
        if let Some(map) = object.as_object_mut() {
            if let Some(seconds) = self.retry_after_secs {
                map.insert("retry_after_secs".to_owned(), Value::from(seconds));
            }
            if let Some(approval_id) = &self.approval_id {
                map.insert("approval_id".to_owned(), Value::String(approval_id.clone()));
            }
            if let Some(expires_at) = &self.expires_at {
                map.insert("expires_at".to_owned(), Value::String(expires_at.clone()));
            }
            if let Some(hash) = &self.args_sha256 {
                map.insert("args_sha256".to_owned(), Value::String(hash.clone()));
            }
        }
        object
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_code_strings_match_protocol() {
        // 这些字符串是跨进程契约，改动必须同步文档与其他实现。
        assert_eq!(ErrorCode::AuthFailure.as_str(), "AUTH_FAILURE");
        assert_eq!(ErrorCode::NotFound.as_str(), "NOT_FOUND");
        assert_eq!(ErrorCode::InvalidArgs.as_str(), "INVALID_ARGS");
        assert_eq!(ErrorCode::ServerError.as_str(), "SERVER_ERROR");
        assert_eq!(ErrorCode::Unreachable.as_str(), "UNREACHABLE");
        assert_eq!(ErrorCode::Timeout.as_str(), "TIMEOUT");
        assert_eq!(ErrorCode::RateLimited.as_str(), "RATE_LIMITED");
        assert_eq!(ErrorCode::PolicyDenied.as_str(), "POLICY_DENIED");
        assert_eq!(ErrorCode::ResultExpired.as_str(), "RESULT_EXPIRED");
        assert_eq!(ErrorCode::ResultCorrupt.as_str(), "RESULT_CORRUPT");
    }

    #[test]
    fn retryable_codes_are_exactly_the_transient_ones() {
        assert!(ErrorCode::ServerError.is_retryable());
        assert!(ErrorCode::Unreachable.is_retryable());
        assert!(ErrorCode::Timeout.is_retryable());
        assert!(ErrorCode::RateLimited.is_retryable());
        // 只读工具重试没有副作用，但下面这些重试也不会成功。
        assert!(!ErrorCode::AuthFailure.is_retryable());
        assert!(!ErrorCode::InvalidArgs.is_retryable());
        assert!(!ErrorCode::PolicyDenied.is_retryable());
        assert!(!ErrorCode::ResultCorrupt.is_retryable());
    }

    #[test]
    fn new_inherits_retryable_from_code() {
        assert!(ToolError::new(ErrorCode::Unreachable, "boom").retryable);
        assert!(!ToolError::new(ErrorCode::InvalidArgs, "boom").retryable);
    }

    #[test]
    fn with_retry_after_marks_retryable_and_serializes() {
        let error = ToolError::new(ErrorCode::RateLimited, "slow down").with_retry_after(7);
        let json = error.to_json();
        assert_eq!(json["code"], "RATE_LIMITED");
        assert_eq!(json["retryable"], true);
        assert_eq!(json["retry_after_secs"], 7);
    }

    #[test]
    fn retry_after_is_omitted_when_unknown() {
        let json = ToolError::new(ErrorCode::RateLimited, "slow down").to_json();
        assert!(json.get("retry_after_secs").is_none());
        assert_eq!(json["retryable"], true);
    }

    #[test]
    fn display_includes_code_and_message() {
        let error = ToolError::invalid_args("缺少参数");
        assert_eq!(error.to_string(), "INVALID_ARGS: 缺少参数");
    }

    #[test]
    fn error_code_serializes_to_protocol_string() {
        let encoded = serde_json::to_string(&ErrorCode::ApprovalRequired).unwrap();
        assert_eq!(encoded, "\"APPROVAL_REQUIRED\"");
    }
}
