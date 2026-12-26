//! MCP 客户端配置形态。
//!
//! 单独成文件的原因：这份序列化契约同时被 Tauri 命令（写 `ts_settings`）、
//! AI 工具层（拼 `mcp__<server>__<tool>`）和运行期连接（stdio / http）读取，
//! 字段名与默认值只应有一处定义，否则三处迟早漂移。

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 服务器列表在 `ts_settings` 里的键名；值是 `McpServerConfig` 数组的 JSON。
pub const KEY_MCP_SERVERS: &str = "ai.mcp_servers_json";

/// 单个敏感环境变量的键名前缀；完整键为 `ai.mcp.secret.<server>.<env_key>`。
///
/// 环境变量值几乎都是 token / path 这类不该进列表回显的内容，统一另存，
/// 配置 JSON 里只留占位符。
pub const KEY_MCP_SECRET_PREFIX: &str = "ai.mcp.secret.";

/// 列表回显时代替真实环境变量值的占位文本；与凭据脱敏的占位保持一致。
pub const SECRET_PLACEHOLDER: &str = "***";

/// MCP 工具名的统一前缀；完整名为 `mcp__<server>__<tool>`。
pub const MCP_TOOL_PREFIX: &str = "mcp__";

/// 服务器名与工具名之间的分隔符；用双下划线避免和工具名里的单下划线混淆。
pub const MCP_NAME_SEPARATOR: &str = "__";

/// 服务器名长度上限：工具名要整体进模型上下文，名字过长会把单个工具撑到不可读。
pub const MAX_SERVER_NAME_CHARS: usize = 64;

/// 传输方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum McpTransport {
    /// 本地子进程，按行收发 JSON-RPC；npx / uvx 启动的 server 多是这一类。
    #[default]
    Stdio,
    /// 远程 Streamable HTTP；一次 POST 一条 JSON-RPC 消息。
    Http,
    /// 旧版 SSE 传输；当前明确不支持，只保留配置形态供前端选择与报错。
    Sse,
}

impl McpTransport {
    /// 给人看的传输名，用于错误串与日志。
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stdio => "stdio",
            Self::Http => "http",
            Self::Sse => "sse",
        }
    }
}

/// 一个外部 MCP 服务器的配置。
///
/// `env` 里只存占位符：真实值按 `ai.mcp.secret.<server>.<key>` 单独落库，
/// 这样列表接口与日志不会因为顺手打印配置而泄露 token。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerConfig {
    /// 唯一名字；工具名前缀用它，必须满足 [`Self::validate_name`]。
    pub name: String,
    /// 传输方式；缺省按 stdio 处理，兼容手写的旧配置。
    #[serde(default)]
    pub transport: McpTransport,
    /// stdio 启动命令；http / sse 时为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// stdio 启动参数。
    #[serde(default)]
    pub args: Vec<String>,
    /// stdio 环境变量；值一律是 [`SECRET_PLACEHOLDER`]，真实值另存。
    #[serde(default)]
    pub env: HashMap<String, String>,
    /// http / sse 地址。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// 是否启用；停用的服务器不连接、不暴露工具。
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

/// `enabled` 的缺省值：手写配置没写这一项时按启用处理。
fn default_enabled() -> bool {
    true
}

impl McpServerConfig {
    /// 校验名字：只允许字母、数字、点、下划线与短横线，且不得包含 `__`。
    ///
    /// 限制 `__` 是因为完整工具名按第一个双下划线切成「服务器 / 工具」，
    /// 名字里再出现会让分发产生歧义。
    pub fn validate_name(name: &str) -> Result<(), String> {
        if name.trim().is_empty() {
            return Err("MCP 服务器名不能为空".to_owned());
        }
        if name.chars().count() > MAX_SERVER_NAME_CHARS {
            return Err(format!("MCP 服务器名 `{name}` 超过 {MAX_SERVER_NAME_CHARS} 个字符"));
        }
        if name.contains(MCP_NAME_SEPARATOR) {
            return Err(format!("MCP 服务器名 `{name}` 不得包含 `{MCP_NAME_SEPARATOR}`"));
        }
        for ch in name.chars() {
            if !(ch.is_ascii_alphanumeric() || ch == '.' || ch == '_' || ch == '-') {
                return Err(format!(
                    "MCP 服务器名 `{name}` 含非法字符 `{ch}`；只允许字母、数字、点、下划线与短横线"
                ));
            }
        }
        Ok(())
    }

    /// 校验整条配置：名字、传输必需字段与 URL 协议。
    pub fn validate(&self) -> Result<(), String> {
        Self::validate_name(&self.name)?;
        match self.transport {
            McpTransport::Stdio => {
                let command = self.command.as_deref().unwrap_or("").trim();
                if command.is_empty() {
                    return Err(format!("MCP 服务器 `{}` 使用 stdio 时必须填 command", self.name));
                }
            }
            McpTransport::Http | McpTransport::Sse => {
                let url = self.url.as_deref().unwrap_or("").trim();
                if !(url.starts_with("http://") || url.starts_with("https://")) {
                    return Err(format!(
                        "MCP 服务器 `{}` 使用 {} 时必须填 http(s) 地址",
                        self.name,
                        self.transport.as_str()
                    ));
                }
            }
        }
        Ok(())
    }

    /// 拼出某个环境变量的密钥键名。
    #[must_use]
    pub fn secret_key(server: &str, env_key: &str) -> String {
        format!("{KEY_MCP_SECRET_PREFIX}{server}.{env_key}")
    }

    /// 生成落库形态：环境变量值统一替换成占位符。
    ///
    /// 前端回传的遮盖值也原样保留，写入时由调用方判断要不要覆盖旧密钥。
    #[must_use]
    pub fn stored(&self) -> Self {
        let mut stored = self.clone();
        for value in stored.env.values_mut() {
            *value = SECRET_PLACEHOLDER.to_owned();
        }
        stored
    }

    /// 从原始 JSON 解析一条配置；`enabled` 缺省时按启用处理。
    pub fn from_value(value: &Value) -> Result<Self, String> {
        serde_json::from_value(value.clone()).map_err(|err| format!("MCP 配置解析失败: {err}"))
    }
}

/// 解析设置表里的服务器数组；空值与空串都按空列表处理。
pub fn parse_servers(raw: Option<&str>) -> Result<Vec<McpServerConfig>, String> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    serde_json::from_str(raw).map_err(|err| format!("MCP 服务器列表 JSON 损坏: {err}"))
}
