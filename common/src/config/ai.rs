//! 内置 AI 的 profile 配置。
//!
//! 约定：密钥**不落盘**。`ApiKeyEnv` 指向一个环境变量名，teamserver 启动时
//! 读取该变量；`Required = true` 时至少要有一个供应商可用，避免线上出现
//! “看起来配了 AI、实际每次调用都 401”的静默故障。
//!
//! 两套写法并存：
//! - 旧版单供应商：顶层 `Provider / BaseUrl / Model / ApiKeyEnv`；
//! - 新版多供应商：`DefaultProvider` + `Providers = [{ ... }]`。
//!
//! 只要 `Providers` 非空就按新版处理，旧字段完全忽略。

use serde::Deserialize;

/// 一个可选供应商的配置。
///
/// 只描述“怎么连、能用哪些模型”，真正的密钥仍由环境变量提供。
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AiProviderConfig {
    /// 供应商稳定 ID，界面和 API 都用它引用；必填且全局唯一。
    #[serde(rename = "Id", alias = "id", default)]
    pub id: String,
    /// 界面显示名；留空时前端回落到 `Id`。
    #[serde(rename = "Label", alias = "label", default)]
    pub label: String,
    /// 协议类型：`openai`（OpenAI 兼容）或 `anthropic`。
    #[serde(rename = "Kind", alias = "kind", default = "default_provider_kind")]
    pub kind: String,
    /// API 根地址，例如 `https://api.deepseek.com/v1`。
    #[serde(rename = "BaseUrl", alias = "base_url", alias = "BaseURL", default)]
    pub base_url: String,
    /// 存放该供应商 API key 的环境变量名。
    #[serde(rename = "ApiKeyEnv", alias = "api_key_env", default = "default_api_key_env")]
    pub api_key_env: String,
    /// 凭证文件路径；环境变量为空时从这里读取 key。
    ///
    /// 文件内容可以是裸 key，也可以是 `RC_AI_KEY=xxx` 这种 `KEY=VALUE` 行；
    /// 路径支持 `~` 开头。文件本身不进版本库，日志只记录路径不记录内容。
    #[serde(rename = "ApiKeyFile", alias = "api_key_file", default)]
    pub api_key_file: String,
    /// 该供应商允许选择的模型列表；顺序即界面顺序。
    #[serde(rename = "Models", alias = "models", default)]
    pub models: Vec<String>,
    /// 未显式指定模型时使用的默认模型；必须出现在 `Models` 中。
    #[serde(rename = "DefaultModel", alias = "default_model", default)]
    pub default_model: String,
    /// 单次回复最大 token；缺省 8192。
    #[serde(rename = "MaxTokens", alias = "max_tokens", default = "default_max_tokens")]
    pub max_tokens: u32,
    /// 该供应商/模型的真实上下文窗口（token）；留空时回落协议内置能力值。
    ///
    /// 这个值宁可写小不可写大：预算会与档位上限取 min，写大只会让请求被上游拒绝。
    #[serde(rename = "ContextWindowTokens", alias = "context_window_tokens", default)]
    pub context_window_tokens: Option<usize>,
    /// 给模型输出预留的 token；留空时使用 8k 默认值。
    #[serde(rename = "OutputReserveTokens", alias = "output_reserve_tokens", default)]
    pub output_reserve_tokens: Option<usize>,
    /// 普通输入 token 的每百万单价（美元）；留空视为未知，费用统计按 0 计。
    #[serde(rename = "InputPricePerMillion", alias = "input_price_per_million", default)]
    pub input_price_per_million: Option<f64>,
    /// 输出 token 的每百万单价（美元）；留空视为未知，费用统计按 0 计。
    #[serde(rename = "OutputPricePerMillion", alias = "output_price_per_million", default)]
    pub output_price_per_million: Option<f64>,
    /// 缓存命中输入 token 的每百万单价（美元）；留空视为未知，费用统计按 0 计。
    #[serde(
        rename = "CachedInputPricePerMillion",
        alias = "cached_input_price_per_million",
        default
    )]
    pub cached_input_price_per_million: Option<f64>,
}

/// 内置 AI 配置。
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AiConfig {
    /// 是否强制要求至少一个可用供应商；true 时全部缺 key 会阻止启动。
    #[serde(rename = "Required", alias = "required", default)]
    pub required: bool,
    /// 旧版单供应商的协议类型：`openai` 或 `anthropic`。
    #[serde(rename = "Provider", alias = "provider", default = "default_provider")]
    pub provider: String,
    /// 旧版单供应商 API 根地址。
    #[serde(rename = "BaseUrl", alias = "base_url", alias = "BaseURL", default)]
    pub base_url: String,
    /// 旧版单供应商模型名。
    #[serde(rename = "Model", alias = "model", default)]
    pub model: String,
    /// 旧版单供应商的密钥环境变量名。
    #[serde(rename = "ApiKeyEnv", alias = "api_key_env", default = "default_api_key_env")]
    pub api_key_env: String,
    /// 旧版单供应商的凭证文件路径；环境变量为空时回退到这里。
    #[serde(rename = "ApiKeyFile", alias = "api_key_file", default)]
    pub api_key_file: String,
    /// 新版：未指定供应商时使用的默认供应商 ID。
    #[serde(rename = "DefaultProvider", alias = "default_provider", default)]
    pub default_provider: String,
    /// 新版：供应商目录。非空时忽略上面的旧版单供应商字段。
    #[serde(rename = "Providers", alias = "providers", default)]
    pub providers: Vec<AiProviderConfig>,
    /// 旧版单供应商的单次回复最大 token；新版每个供应商各自配置。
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
    /// 是否在“成功且有工具调用”的回合结束后自动蒸馏知识；默认开启。
    #[serde(rename = "AutoDistill", alias = "auto_distill", default = "default_auto_distill")]
    pub auto_distill: bool,
    /// 默认上下文预算档位：`standard` / `extended` / `deep`；缺省 standard。
    ///
    /// 单次请求可以显式覆盖；这里只是运行时的默认值。
    #[serde(rename = "ContextTier", alias = "context_tier", default = "default_context_tier")]
    pub context_tier: String,
    /// 单次 run 允许的模型上下文窗口硬上限（token）；预算会再按档位与模型窗口取 min。
    ///
    /// 默认 1M 只是“不额外卡死 deep 档”的上限，标准档的 128k 由档位单独压住。
    #[serde(
        rename = "MaxContextTokens",
        alias = "max_context_tokens",
        default = "default_max_context_tokens"
    )]
    pub max_context_tokens: usize,
    /// 单次 run 的费用上限（美元）；留空表示不启用费用闸门。
    #[serde(rename = "MaxRunCostUsd", alias = "max_run_cost_usd", default)]
    pub max_run_cost_usd: Option<f64>,
    /// 单次 run 累计允许消耗的 token（输入 + 输出 + 缓存命中），超限立即停止。
    #[serde(rename = "MaxRunTokens", alias = "max_run_tokens", default = "default_max_run_tokens")]
    pub max_run_tokens: usize,
    /// 上下文压缩后保留的近期消息条数（至少 1 条）。
    #[serde(
        rename = "ContextKeepMessages",
        alias = "context_keep_messages",
        default = "default_context_keep_messages"
    )]
    pub context_keep_messages: usize,
    /// 工具结果内联上限（字节）；超过该值转入结果库，只把压缩视图喂给模型。
    #[serde(
        rename = "InlineLimitBytes",
        alias = "inline_limit_bytes",
        default = "default_inline_limit_bytes"
    )]
    pub inline_limit_bytes: usize,
    /// `result_read` 单页返回的字节数。
    #[serde(
        rename = "ResultPageBytes",
        alias = "result_page_bytes",
        default = "default_result_page_bytes"
    )]
    pub result_page_bytes: usize,

    /// 外部 MCP server 清单：让内置 AI 连接第三方工具服务器。
    ///
    /// 每个 server 支持 stdio（拉起子进程，JSON-RPC over 标准输入输出）或
    /// http（Streamable HTTP，与 teamserver 自己的 /mcp 端点同协议）两类。
    /// 外部工具名统一加 `mcp.<server>.<tool>` 前缀并入内置工具表，
    /// 与内置工具冲突时内置优先并告警。外部 server 崩溃不影响主循环。
    #[serde(rename = "McpServers", alias = "mcp_servers", default = "default_mcp_servers")]
    pub mcp_servers: Vec<McpServerConfig>,

    /// 目标主机文件索引开关；默认关闭（文件列表本身是敏感信息）。
    #[serde(
        rename = "RemoteIndexEnabled",
        alias = "remote_index_enabled",
        default = "default_remote_index_enabled"
    )]
    pub remote_index_enabled: bool,
    /// 单 agent 远端索引条目上限；超出按目录深度截断并标「不完整」。
    #[serde(
        rename = "RemoteIndexMaxEntries",
        alias = "remote_index_max_entries",
        default = "default_remote_index_max_entries"
    )]
    pub remote_index_max_entries: usize,
}

/// 外部 MCP server 的传输类型。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub enum McpServerKind {
    /// 标准输入输出：teamserver 拉起子进程，按行发送/接收 JSON-RPC。
    #[serde(rename = "stdio", alias = "Stdio")]
    Stdio,
    /// Streamable HTTP：与 teamserver 自己的 /mcp 端点同协议。
    #[serde(rename = "http", alias = "Http", alias = "HTTP")]
    Http,
}

/// 外部工具的默认风险档位：需要一次性确认。
fn default_mcp_risk() -> String {
    "confirm".to_owned()
}

/// 外部工具调用的默认超时秒数：30 秒，够一次普通工具往返。
fn default_mcp_call_timeout_sec() -> u64 {
    30
}

/// 默认外部 MCP server 清单：空，不强制接入任何外部工具。
fn default_mcp_servers() -> Vec<McpServerConfig> {
    Vec::new()
}

/// 单个外部 MCP server 的配置。
///
/// 密钥不落盘：stdio server 若需要凭证，由它自己的环境或启动参数提供，
/// teamserver 只负责拉起与通信。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct McpServerConfig {
    /// server 稳定 ID，前缀命名空间与审计都引用它；必填且全局唯一。
    #[serde(rename = "Name", alias = "name", default)]
    pub name: String,
    /// 传输类型：`stdio` 或 `http`。
    #[serde(rename = "Kind", alias = "kind", default = "default_mcp_kind")]
    pub kind: McpServerKind,
    /// stdio 模式：要拉起的命令（含路径）。
    #[serde(rename = "Command", alias = "command", default)]
    pub command: String,
    /// stdio 模式：命令参数。
    #[serde(rename = "Args", alias = "args", default)]
    pub args: Vec<String>,
    /// http 模式：服务端地址，例如 `http://127.0.0.1:9000/mcp`。
    #[serde(rename = "Url", alias = "url", default)]
    pub url: String,
    /// 该 server 上外部工具的风险档位：
    /// `confirm`（默认，需人工确认）、`danger`（同 confirm 但标记高危）、
    /// `disabled`（整 server 不接入，工具直接报不可用）。
    #[serde(rename = "Risk", alias = "risk", default = "default_mcp_risk")]
    pub risk: String,
    /// 单次工具调用的超时秒数；超过按失败处理。
    #[serde(
        rename = "CallTimeoutSec",
        alias = "call_timeout_sec",
        default = "default_mcp_call_timeout_sec"
    )]
    pub call_timeout_sec: u64,
}

/// 默认传输类型：stdio。
fn default_mcp_kind() -> McpServerKind {
    McpServerKind::Stdio
}

/// 默认协议类型：OpenAI 兼容。
fn default_provider_kind() -> String {
    "openai".to_owned()
}

/// 旧版默认 provider：OpenAI 兼容。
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

/// 默认开启自动蒸馏：成功回合的操作经验直接沉淀，不需要人工再点一次。
fn default_auto_distill() -> bool {
    true
}

/// 默认上下文预算档位：标准档，避免深读档被无意开启。
fn default_context_tier() -> String {
    "standard".to_owned()
}

/// 默认上下文窗口硬上限：1M token。
///
/// 这里不再是“实际可用窗口”：标准档 128k、扩展档 400k 由档位常量单独压住，
/// deep 档才需要这个 1M 上限，否则默认 100k 会把深读档直接卡死。
fn default_max_context_tokens() -> usize {
    1_000_000
}

/// 默认单 run token 上限：200k，约等于两倍上下文，允许压缩后继续推进。
fn default_max_run_tokens() -> usize {
    200_000
}

/// 默认压缩后保留 4 条近期原文。
fn default_context_keep_messages() -> usize {
    4
}

/// 默认工具结果内联上限 16 KiB。
fn default_inline_limit_bytes() -> usize {
    16 * 1024
}

/// 默认 `result_read` 单页 16 KiB。
fn default_result_page_bytes() -> usize {
    16 * 1024
}

/// 默认关闭目标主机文件索引：文件路径与大小本身即敏感信息。
fn default_remote_index_enabled() -> bool {
    false
}

/// 默认单 agent 远端索引条目上限：20 万条（与 `REMOTE_MAX_ENTRIES` 对齐）。
fn default_remote_index_max_entries() -> usize {
    200_000
}
