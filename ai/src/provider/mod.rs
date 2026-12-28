//! AI provider 客户端：OpenAI 兼容协议与 Anthropic Messages 协议两条线。
//!
//! 两者都走流式（SSE），把增量文本实时转给调用方；工具调用则聚合完整后
//! 一次性返回。上游偶发 429/5xx 时做指数退避重试，但**只要已经向用户吐出
//! 过文本就不再重试**，避免界面出现重复片段。

mod anthropic;
mod mock;
mod openai;
mod sse;

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use serde::Serialize;
use thiserror::Error;

use crate::types::{AssistantTurn, ChatMessage, ToolDefinition};

pub use mock::MockTurn;
pub use sse::SseDecoder;

/// 含首次请求在内的最大尝试次数。
const MAX_ATTEMPTS: u32 = 4;
/// 首次重试等待毫秒；之后每次翻倍。
const RETRY_BASE_DELAY_MS: u64 = 1000;
/// 上游 `Retry-After` 头的单次最大等待上限（30 秒），防止恶意或异常超长头卡死 run。
const MAX_RETRY_AFTER_MS: u64 = 30_000;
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
    /// 测试/离线用的脚本化 provider，不发起任何网络请求。
    Mock,
}

impl ProviderKind {
    /// 从 profile 字符串解析；大小写不敏感。
    pub fn parse(raw: &str) -> Result<Self, ProviderError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "openai" | "openai_compat" => Ok(Self::OpenAi),
            "anthropic" | "claude" => Ok(Self::Anthropic),
            "mock" => Ok(Self::Mock),
            other => Err(ProviderError::Config(format!(
                "不支持的 provider `{other}`，只接受 openai、anthropic 或 mock"
            ))),
        }
    }

    /// 稳定的小写名字，用于日志与错误信息。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Anthropic => "anthropic",
            Self::Mock => "mock",
        }
    }

    /// 该协议的静态能力矩阵。
    ///
    /// 这里是“协议层能做什么”的上限，具体模型仍可能更弱（例如某些
    /// OpenAI 兼容网关不支持并行工具调用）；调用方必须按此值做前置拒绝，
    /// 不能假设模型一定能看图或多工具并发。
    pub const fn capabilities(self) -> ProviderCapabilities {
        match self {
            Self::OpenAi => ProviderCapabilities {
                tool_calling: true,
                parallel_tool_calls: true,
                // OpenAI 兼容协议本身不规定视觉能力，按不同模型差异处理；
                // 默认关闭，避免把截图发给不支持的网关。
                vision: false,
                json_schema: true,
                max_context_tokens: 128_000,
                max_output_tokens: 8_192,
            },
            Self::Anthropic => ProviderCapabilities {
                tool_calling: true,
                parallel_tool_calls: true,
                vision: true,
                json_schema: false,
                max_context_tokens: 200_000,
                max_output_tokens: 8_192,
            },
            Self::Mock => ProviderCapabilities {
                tool_calling: true,
                parallel_tool_calls: false,
                // 打开视觉能力，便于在离线测试里覆盖截图链路。
                vision: true,
                json_schema: false,
                max_context_tokens: 32_000,
                max_output_tokens: 4_096,
            },
        }
    }
}

/// 协议能力矩阵，供状态接口与工具前置校验共用。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ProviderCapabilities {
    /// 是否支持工具调用。
    pub tool_calling: bool,
    /// 是否支持一轮返回多个工具调用。
    pub parallel_tool_calls: bool,
    /// 是否支持图片输入。
    pub vision: bool,
    /// 是否支持 JSON Schema 约束输出。
    pub json_schema: bool,
    /// 协议允许的最大上下文 token。
    pub max_context_tokens: u32,
    /// 协议允许的单次最大输出 token。
    pub max_output_tokens: u32,
}

/// 构造客户端所需的全部参数。
///
/// 手写 `Debug` 而不用派生：`api_key` 一旦被 `{:?}` 打进日志就是泄漏，
/// 这里固定输出 `redacted`。
#[derive(Clone)]
pub struct ProviderConfig {
    /// 协议类型。
    pub kind: ProviderKind,
    /// API 根地址，例如 `https://api.deepseek.com/v1`。
    pub base_url: String,
    /// 明文密钥；只存在于内存，绝不写日志。
    pub api_key: String,
    /// 单次回复最大 token。
    pub max_tokens: u32,
}

impl std::fmt::Debug for ProviderConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProviderConfig")
            .field("kind", &self.kind)
            .field("base_url", &self.base_url)
            .field("api_key", &"redacted")
            .field("max_tokens", &self.max_tokens)
            .finish()
    }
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
        /// 上游 `Retry-After` / `retry-after-ms` 建议等待毫秒（已按上限夹紧）。
        retry_after_ms: Option<u64>,
    },
    /// 流式帧无法解析，或工具参数不是合法 JSON。
    #[error("AI 流解析失败：{0}")]
    Stream(String),
    /// 上游成功但既没有文本也没有工具调用。
    #[error("AI 未返回任何内容")]
    Empty,
}

impl ProviderError {
    /// 上游账号池整体不可用：网关没有任何可用账号（冷却 / 软限流）。
    ///
    /// 这类失败不会在几秒内自愈，重试只会让界面长时间停在「正在重试」，
    /// 因此上层要据此快速失败，并把原因直接讲给操作员。
    #[must_use]
    pub fn is_pool_exhausted(&self) -> bool {
        match self {
            Self::Status { status, body, .. } => {
                // 网关统一的“无可用账号”文案；大小写不敏感，避免受上游措辞变化影响。
                *status == 503 && body.to_ascii_lowercase().contains("no usable account")
            }
            // 其它错误没有账号池语义。
            Self::Config(_) | Self::Http(_) | Self::Stream(_) | Self::Empty => false,
        }
    }

    /// 给操作员看的中文失败说明。
    ///
    /// 能判断出具体病因时替换掉原始英文错误；判断不出来时原样返回，避免把
    /// 有用的排查信息吞掉。
    #[must_use]
    pub fn operator_message(&self) -> String {
        if self.is_pool_exhausted() {
            return "上游模型池不可用：网关当前没有可用账号（冷却或软限流），重试不会很快恢复。请切换到其它模型，或稍后再试。".to_owned();
        }
        if let Self::Status { status, .. } = self {
            match *status {
                // 密钥与模型名不匹配时网关也返回 401/403，重试无意义。
                401 | 403 => {
                    return format!(
                        "上游拒绝鉴权（HTTP {status}）：请检查 AI Key 与模型名是否匹配。"
                    );
                }
                // 限流是短时现象，提示等待与切换两条路。
                429 => {
                    return "上游限流（HTTP 429）：请稍后重试，或切换到其它模型。".to_owned();
                }
                // 其它状态码保留原始错误，方便排查上游返回体。
                _ => {}
            }
        }
        self.to_string()
    }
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
    /// mock 脚本；仅 `kind == Mock` 时存在。
    mock: Option<Arc<mock::MockScript>>,
}

/// 只暴露协议与地址，不输出密钥和脚本内容。
impl std::fmt::Debug for ProviderClient {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProviderClient")
            .field("kind", &self.config.kind)
            .field("base_url", &self.config.base_url)
            .field("mock", &self.mock.is_some())
            .finish()
    }
}

impl ProviderClient {
    /// 当前协议的能力矩阵。
    ///
    /// 只读快照，供上层做「这个模型能不能看图」这类前置判断；具体模型
    /// 可能弱于协议上限，拿到 `false` 必须走降级路径（截图存盘），
    /// 不能假设模型一定看得懂图片。
    pub fn capabilities(&self) -> ProviderCapabilities {
        self.config.kind.capabilities()
    }

    /// 构造客户端。`api_key` 为空视为配置错误。
    ///
    /// 多个供应商及热重载实例共享同一个进程级 `reqwest::Client`（内部 `Arc` 计数），
    /// 避免重复建立 TLS 会话缓存与底层连接池。
    pub fn new(config: ProviderConfig) -> Result<Self, ProviderError> {
        if config.base_url.trim().is_empty() {
            return Err(ProviderError::Config("base_url 不能为空".to_owned()));
        }
        if config.api_key.trim().is_empty() {
            return Err(ProviderError::Config("API key 为空，请设置对应的环境变量".to_owned()));
        }
        let http = shared_http_client()?;
        Ok(Self { http, config, mock: None })
    }

    /// 构造脚本化 mock 客户端，不联网。
    ///
    /// 只给单测、评测和离线演示使用；脚本用尽后按 `Empty` 失败，避免
    /// 静默返回空回复让上层误判成功。
    pub fn new_mock(turns: Vec<MockTurn>) -> Self {
        let config = ProviderConfig {
            kind: ProviderKind::Mock,
            base_url: "mock://local".to_owned(),
            api_key: "mock".to_owned(),
            max_tokens: 8_192,
        };
        Self {
            http: reqwest::Client::new(),
            config,
            mock: Some(Arc::new(mock::MockScript::new(turns))),
        }
    }

    /// 跑完整一轮对话：发请求、收流、聚合成一条 assistant 回复。
    ///
    /// `on_text` 在每个文本增量到达时调用。已经输出过文本后发生网络错误
    /// 会直接失败，不再重试，避免重复内容。
    pub async fn complete_turn(
        &self,
        model: &str,
        system: &str,
        messages: &[ChatMessage],
        tools: &[ToolDefinition],
        force_tool_use: bool,
        on_text: &mut (dyn FnMut(&str) + Send),
        on_reasoning: &mut (dyn FnMut(&str) + Send),
    ) -> Result<AssistantTurn, ProviderError> {
        // mock 不走网络，也不参与重试；文本仍按增量回调，保证与真实
        // provider 的流式路径行为一致。
        if let Some(script) = &self.mock {
            return script.next(on_text, on_reasoning);
        }

        let mut attempt: u32 = 0;
        loop {
            attempt += 1;
            let mut emitted = false;
            let outcome = {
                let mut forward = |text: &str| {
                    emitted = true;
                    on_text(text);
                };
                // 推理增量不算「已输出正文」：只有正文发出去后才禁止重试，
                // 否则思考流派发中途断线会把已展示的推理重复一遍。
                let mut forward_reasoning = |text: &str| {
                    on_reasoning(text);
                };
                match self.config.kind {
                    ProviderKind::OpenAi => {
                        openai::complete(
                            &self.http,
                            &self.config,
                            model,
                            system,
                            messages,
                            tools,
                            force_tool_use,
                            &mut forward,
                            &mut forward_reasoning,
                        )
                        .await
                    }
                    ProviderKind::Anthropic => {
                        anthropic::complete(
                            &self.http,
                            &self.config,
                            model,
                            system,
                            messages,
                            tools,
                            force_tool_use,
                            &mut forward,
                            &mut forward_reasoning,
                        )
                        .await
                    }
                    // mock 已在函数开头提前返回；走到这里说明客户端没挂脚本。
                    ProviderKind::Mock => {
                        Err(ProviderError::Config("mock provider 未配置脚本".to_owned()))
                    }
                }
            };

            match outcome {
                Ok(turn) => return Ok(turn),
                Err(error) if attempt < MAX_ATTEMPTS && !emitted && is_retryable(&error) => {
                    // 优先遵循上游 Retry-After 头（已按上限夹紧），缺省退回指数退避 1s/2s/4s。
                    let delay = retry_delay_ms(attempt, &error);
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

/// 取进程级共享 HTTP 客户端（构造一次，所有供应商与热重载实例复用连接池与 TLS 会话）。
fn shared_http_client() -> Result<reqwest::Client, ProviderError> {
    static SHARED: OnceLock<reqwest::Client> = OnceLock::new();
    if let Some(client) = SHARED.get() {
        return Ok(client.clone());
    }
    let built = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(CONNECT_TIMEOUT_SECS))
        .timeout(Duration::from_secs(REQUEST_TIMEOUT_SECS))
        .build()?;
    Ok(SHARED.get_or_init(|| built).clone())
}

/// 计算本轮重试等待毫秒：优先使用上游 `Retry-After`，否则走 `1s * 2^(attempt-1)` 指数退避。
fn retry_delay_ms(attempt: u32, error: &ProviderError) -> u64 {
    if let ProviderError::Status { retry_after_ms: Some(ms), .. } = error {
        return (*ms).clamp(1, MAX_RETRY_AFTER_MS);
    }
    RETRY_BASE_DELAY_MS.saturating_mul(1_u64 << attempt.saturating_sub(1).min(10))
}

/// 从 HTTP 响应头提取重试等待毫秒：优先 `retry-after-ms`，其次标准 `retry-after`（秒）。
///
/// 无法解析（如未知日期格式或非正数）返回 `None`，调用方退回本地指数退避；
/// 超大数值统一夹到 [`MAX_RETRY_AFTER_MS`]，防止单次限流把 run 卡死数小时。
pub(super) fn parse_retry_after_ms(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    if let Some(raw) = headers.get("retry-after-ms").and_then(|v| v.to_str().ok())
        && let Ok(ms) = raw.trim().parse::<u64>()
        && ms > 0
    {
        return Some(ms.min(MAX_RETRY_AFTER_MS));
    }
    if let Some(raw) = headers.get(reqwest::header::RETRY_AFTER).and_then(|v| v.to_str().ok()) {
        let trimmed = raw.trim();
        if let Ok(secs) = trimmed.parse::<u64>()
            && secs > 0
        {
            return Some(secs.saturating_mul(1_000).min(MAX_RETRY_AFTER_MS));
        }
        if let Ok(secs) = trimmed.parse::<f64>()
            && secs.is_finite()
            && secs > 0.0
        {
            let ms = (secs * 1_000.0).ceil() as u64;
            return Some(ms.clamp(1, MAX_RETRY_AFTER_MS));
        }
    }
    None
}

/// 是否值得重试：网络错误或 429/5xx。
fn is_retryable(error: &ProviderError) -> bool {
    // 账号池整体不可用属于“等几分钟也不会好”的失败，重试只会拖长界面卡顿。
    if error.is_pool_exhausted() {
        return false;
    }
    match error {
        ProviderError::Http(_) => true,
        ProviderError::Status { status, .. } => retryable_status(*status),
        ProviderError::Config(_) | ProviderError::Stream(_) | ProviderError::Empty => false,
    }
}

#[cfg(test)]
mod tests;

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
fn status_error(status: u16, retry_after_ms: Option<u64>, body: &str) -> ProviderError {
    ProviderError::Status { status, body: truncate_body(body), retry_after_ms }
}
