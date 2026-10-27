//! AI provider 客户端：OpenAI 兼容协议与 Anthropic Messages 协议两条线。
//!
//! 两者都走流式（SSE），把增量文本实时转给调用方；工具调用则聚合完整后
//! 一次性返回。上游偶发 429/5xx 时做指数退避重试，但**只要已经向用户吐出
//! 过文本就不再重试**，避免界面出现重复片段。

mod anthropic;
mod openai;
mod sse;

use std::time::Duration;

use thiserror::Error;

use crate::ai::types::{AssistantTurn, ChatMessage, ToolDefinition};

pub use sse::SseDecoder;

/// 含首次请求在内的最大尝试次数。
const MAX_ATTEMPTS: u32 = 4;
/// 首次重试等待毫秒；之后每次翻倍。
const RETRY_BASE_DELAY_MS: u64 = 1000;
/// 建立 TCP 连接的超时秒数。
const CONNECT_TIMEOUT_SECS: u64 = 15;
/// 单次请求（含流式读取）的总超时秒数。
const REQUEST_TIMEOUT_SECS: u64 = 300;

/// 支持的 provider 类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderKind {
    /// OpenAI 兼容协议，覆盖 DeepSeek、通义、Ollama、vLLM 等。
    OpenAi,
    /// Anthropic 原生 Messages 协议。
    Anthropic,
}

impl ProviderKind {
    /// 从 profile 字符串解析；大小写不敏感。
    pub fn parse(raw: &str) -> Result<Self, ProviderError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "openai" | "openai_compat" => Ok(Self::OpenAi),
            "anthropic" | "claude" => Ok(Self::Anthropic),
            other => Err(ProviderError::Config(format!(
                "不支持的 provider `{other}`，只接受 openai 或 anthropic"
            ))),
        }
    }

    /// 稳定的小写名字，用于日志与错误信息。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Anthropic => "anthropic",
        }
    }
}

/// 构造客户端所需的全部参数。
#[derive(Debug, Clone)]
pub struct ProviderConfig {
    /// 协议类型。
    pub kind: ProviderKind,
    /// API 根地址，例如 `https://api.deepseek.com/v1`。
    pub base_url: String,
    /// 明文密钥；只存在于内存，绝不写日志。
    pub api_key: String,
    /// 模型名。
    pub model: String,
    /// 单次回复最大 token。
    pub max_tokens: u32,
}

/// provider 调用错误。
#[derive(Debug, Error)]
pub enum ProviderError {
    /// 配置不完整或取值非法。
    #[error("AI 配置错误：{0}")]
    Config(String),
    /// 网络层失败（连接、超时、读流中断）。
    #[error("AI 网络错误：{0}")]
    Http(#[from] reqwest::Error),
    /// 上游返回非 2xx。
    #[error("AI 接口返回 HTTP {status}：{body}")]
    Status {
        /// HTTP 状态码。
        status: u16,
        /// 截断后的响应体，便于排查。
        body: String,
    },
    /// 流式帧无法解析，或工具参数不是合法 JSON。
    #[error("AI 流解析失败：{0}")]
    Stream(String),
    /// 上游成功但既没有文本也没有工具调用。
    #[error("AI 未返回任何内容")]
    Empty,
}

/// 判断该状态码是否值得重试。
fn retryable_status(status: u16) -> bool {
    status == 429 || (500..=599).contains(&status)
}

/// 真正的 HTTP 客户端。
pub struct ProviderClient {
    /// 复用的连接池；构造一次，全进程共享。
    http: reqwest::Client,
    /// 不变的 provider 参数。
    config: ProviderConfig,
}

impl ProviderClient {
    /// 构造客户端。`api_key` 为空视为配置错误。
    pub fn new(config: ProviderConfig) -> Result<Self, ProviderError> {
        if config.base_url.trim().is_empty() {
            return Err(ProviderError::Config("base_url 不能为空".to_owned()));
        }
        if config.model.trim().is_empty() {
            return Err(ProviderError::Config("model 不能为空".to_owned()));
        }
        if config.api_key.trim().is_empty() {
            return Err(ProviderError::Config("API key 为空，请设置对应的环境变量".to_owned()));
        }
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(CONNECT_TIMEOUT_SECS))
            .timeout(Duration::from_secs(REQUEST_TIMEOUT_SECS))
            .build()?;
        Ok(Self { http, config })
    }

    /// 只读配置，供运行记录写入模型名。
    pub const fn config(&self) -> &ProviderConfig {
        &self.config
    }

    /// 跑完整一轮对话：发请求、收流、聚合成一条 assistant 回复。
    ///
    /// `on_text` 在每个文本增量到达时调用。已经输出过文本后发生网络错误
    /// 会直接失败，不再重试，避免重复内容。
    pub async fn complete_turn(
        &self,
        system: &str,
        messages: &[ChatMessage],
        tools: &[ToolDefinition],
        on_text: &mut (dyn FnMut(&str) + Send),
    ) -> Result<AssistantTurn, ProviderError> {
        let mut attempt: u32 = 0;
        loop {
            attempt += 1;
            let mut emitted = false;
            let outcome = {
                let mut forward = |text: &str| {
                    emitted = true;
                    on_text(text);
                };
                match self.config.kind {
                    ProviderKind::OpenAi => {
                        openai::complete(
                            &self.http,
                            &self.config,
                            system,
                            messages,
                            tools,
                            &mut forward,
                        )
                        .await
                    }
                    ProviderKind::Anthropic => {
                        anthropic::complete(
                            &self.http,
                            &self.config,
                            system,
                            messages,
                            tools,
                            &mut forward,
                        )
                        .await
                    }
                }
            };

            match outcome {
                Ok(turn) => return Ok(turn),
                Err(error) if attempt < MAX_ATTEMPTS && !emitted && is_retryable(&error) => {
                    // 指数退避：1s、2s、4s。
                    let delay = RETRY_BASE_DELAY_MS.saturating_mul(1_u64 << (attempt - 1));
                    tracing::warn!(
                        provider = self.config.kind.as_str(),
                        attempt,
                        delay_ms = delay,
                        error = %error,
                        "AI 请求失败，准备重试"
                    );
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                }
                Err(error) => return Err(error),
            }
        }
    }
}

/// 是否值得重试：网络错误或 429/5xx。
fn is_retryable(error: &ProviderError) -> bool {
    match error {
        ProviderError::Http(_) => true,
        ProviderError::Status { status, .. } => retryable_status(*status),
        ProviderError::Config(_) | ProviderError::Stream(_) | ProviderError::Empty => false,
    }
}

/// 把响应体截断到固定长度，防止错误信息把日志撑爆。
fn truncate_body(body: &str) -> String {
    /// 错误信息里保留的最大字符数。
    const MAX_BODY_CHARS: usize = 2000;
    if body.chars().count() <= MAX_BODY_CHARS {
        return body.to_owned();
    }
    let mut truncated: String = body.chars().take(MAX_BODY_CHARS).collect();
    truncated.push_str("…(已截断)");
    truncated
}

/// 统一的非 2xx 转错误。
fn status_error(status: u16, body: &str) -> ProviderError {
    ProviderError::Status { status, body: truncate_body(body) }
}
