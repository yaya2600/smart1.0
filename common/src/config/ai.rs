//! 内置 AI 的 profile 配置。
//!
//! 约定：密钥**不落盘**。`ApiKeyEnv` 指向一个环境变量名，teamserver 启动时
//! 读取该变量；`Required = true` 时变量缺失会直接启动失败，避免线上出现
//! “看起来配了 AI、实际每次调用都 401”的静默故障。

use serde::Deserialize;

/// 内置 AI 配置。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AiConfig {
    /// 是否强制要求 API key；true 时缺失会阻止启动。
    #[serde(rename = "Required", alias = "required", default)]
    pub required: bool,
    /// provider 类型：`openai`（OpenAI 兼容）或 `anthropic`。
    #[serde(rename = "Provider", alias = "provider", default = "default_provider")]
    pub provider: String,
    /// API 根地址，例如 `https://api.deepseek.com/v1`。
    #[serde(rename = "BaseUrl", alias = "base_url", alias = "BaseURL", default)]
    pub base_url: String,
    /// 模型名，例如 `deepseek-chat`。
    #[serde(rename = "Model", alias = "model", default)]
    pub model: String,
    /// 存放 API key 的环境变量名。
    #[serde(rename = "ApiKeyEnv", alias = "api_key_env", default = "default_api_key_env")]
    pub api_key_env: String,
    /// 单次回复的最大 token 数。
    #[serde(rename = "MaxTokens", alias = "max_tokens", default = "default_max_tokens")]
    pub max_tokens: u32,
    /// 单次 run 允许的最大模型轮次（含工具调用轮）。
    #[serde(
        rename = "MaxToolRounds",
        alias = "max_tool_rounds",
        default = "default_max_tool_rounds"
    )]
    pub max_tool_rounds: u32,
    /// 单次 run 的总超时秒数。
    #[serde(
        rename = "RunTimeoutSec",
        alias = "run_timeout_sec",
        default = "default_run_timeout_sec"
    )]
    pub run_timeout_sec: u64,
}

/// 默认 provider：OpenAI 兼容。
fn default_provider() -> String {
    "openai".to_owned()
}

/// 默认密钥环境变量名。
fn default_api_key_env() -> String {
    "RC_AI_API_KEY".to_owned()
}

/// 默认最大 token：8192，够一次多工具调用。
fn default_max_tokens() -> u32 {
    8192
}

/// 默认最大轮次：40，防止模型无限循环。
fn default_max_tool_rounds() -> u32 {
    40
}

/// 默认 run 超时：30 分钟。
fn default_run_timeout_sec() -> u64 {
    1800
}
