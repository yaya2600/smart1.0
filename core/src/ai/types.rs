//! AI 工具层的公共类型：工具定义、错误、返回内容。

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// 一个暴露给模型的工具定义。
///
/// `name` 用 `String` 而不是 `&'static str`：工具名来自模型回包，
/// 只能在运行期解析，编译期无法固定成字面量。
/// 反而表达不了。
#[derive(Debug, Clone)]
pub struct ToolDefinition {
    /// 工具名；模型用这个名字发起调用。
    pub name: String,
    /// 给模型看的中文说明，写清前置条件与返回值。
    pub description: String,
    /// JSON Schema 形式的参数定义。
    pub input_schema: Value,
}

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

/// 工具返回的一块内容。
///
/// 工具结果的 `content` 数组就是这个形状：文本块与图片块可以同时返回。
#[derive(Debug, Clone)]
pub enum ToolContent {
    /// 文本结果，通常是 JSON 字符串。
    Text(String),
    /// 图片结果，`data` 是 base64。
    Image {
        /// 图片 MIME，例如 `image/png`。
        mime_type: String,
        /// base64 编码后的图片字节。
        data: String,
    },
}

/// 一次成功调用的返回值。
#[derive(Debug, Clone)]
pub struct ToolOutcome {
    /// 返回给模型的内容块。
    pub content: Vec<ToolContent>,
    /// 结构化结果，供服务端审计与 `run_task` 汇总使用。
    pub structured: Value,
}

impl ToolOutcome {
    /// 纯文本结果：`structured` 同时序列化成一段 JSON 文本。
    pub fn text(value: Value) -> Self {
        let text = serde_json::to_string(&value).unwrap_or_else(|_| "{}".to_owned());
        Self { content: vec![ToolContent::Text(text)], structured: value }
    }

    /// 文本 + 图片结果。
    pub fn with_image(value: Value, mime_type: String, bytes: &[u8]) -> Self {
        use base64::Engine as _;
        use base64::engine::general_purpose::STANDARD as BASE64;

        let text = serde_json::to_string(&value).unwrap_or_else(|_| "{}".to_owned());
        Self {
            content: vec![
                ToolContent::Text(text),
                ToolContent::Image { mime_type, data: BASE64.encode(bytes) },
            ],
            structured: value,
        }
    }
}

/// 把工具结果压成 `content` 数组的 JSON 形式。
pub fn content_to_json(outcome: &ToolOutcome) -> Value {
    let items: Vec<Value> = outcome
        .content
        .iter()
        .map(|item| match item {
            ToolContent::Text(text) => json!({ "type": "text", "text": text }),
            ToolContent::Image { mime_type, data } => {
                json!({ "type": "image", "mimeType": mime_type, "data": data })
            }
        })
        .collect();
    Value::Array(items)
}
/// 对话角色。system 单独传，不进入消息列表。
///
/// 需要落盘恢复会话，因此实现 serde；保存的是稳定的 `user` / `assistant`
/// 字符串，不依赖枚举顺序，后续加角色也不会读坏旧数据。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatRole {
    /// 用户输入，也承载工具结果。
    User,
    /// 模型回复，可包含文本与工具调用。
    Assistant,
}

/// 工具结果里随文本一起回填的一张图片。
///
/// `screen_read` 抓到的单帧快照必须让模型真正「看到」，因此和文本一起
/// 挂在 `ToolResult` 上。`data` 是 base64，不带 `data:` 前缀；前缀由
/// 各 provider 在翻译请求时按自己的格式拼接。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolImage {
    /// 图片 MIME，例如 `image/jpeg`。
    pub mime_type: String,
    /// base64 编码后的图片字节。
    pub data: String,
}

/// 一条消息里的内容块。
///
/// 用相邻标签（`type` + `value`）而不是内部标签：`Text` 是 newtype 变体，
/// serde 的内部标签无法序列化它；相邻标签对三种变体都稳定。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum MessageBlock {
    /// 普通文本。
    Text(String),
    /// 模型请求调用工具。
    ToolUse {
        /// 调用 ID，回填工具结果时必须原样带回。
        id: String,
        /// 工具名。
        name: String,
        /// 已经解析好的参数对象。
        input: Value,
    },
    /// 工具执行结果，作为下一条用户消息回填。
    ToolResult {
        /// 对应的工具调用 ID。
        tool_use_id: String,
        /// 文本结果。
        content: String,
        /// 是否表示失败。
        is_error: bool,
        /// 随结果返回的图片；老会话存档没有这个字段，按空表读。
        #[serde(default)]
        images: Vec<ToolImage>,
    },
}

/// 一条对话消息。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    /// 角色。
    pub role: ChatRole,
    /// 内容块，顺序即发送顺序。
    pub blocks: Vec<MessageBlock>,
}

impl ChatMessage {
    /// 构造一条纯文本用户消息。
    pub fn user_text(text: impl Into<String>) -> Self {
        Self { role: ChatRole::User, blocks: vec![MessageBlock::Text(text.into())] }
    }

    /// 构造一条纯文本 assistant 消息。
    pub fn assistant_text(text: impl Into<String>) -> Self {
        Self { role: ChatRole::Assistant, blocks: vec![MessageBlock::Text(text.into())] }
    }

    /// 构造一条承载工具结果的用户消息。
    pub fn tool_result(
        tool_use_id: impl Into<String>,
        content: impl Into<String>,
        is_error: bool,
    ) -> Self {
        Self::tool_result_with_images(tool_use_id, content, is_error, Vec::new())
    }

    /// 构造一条「文本 + 图片」的工具结果消息。
    ///
    /// 图片按传入顺序贴在文本之后；没有图片时与 [`ChatMessage::tool_result`]
    /// 完全等价。
    pub fn tool_result_with_images(
        tool_use_id: impl Into<String>,
        content: impl Into<String>,
        is_error: bool,
        images: Vec<ToolImage>,
    ) -> Self {
        Self {
            role: ChatRole::User,
            blocks: vec![MessageBlock::ToolResult {
                tool_use_id: tool_use_id.into(),
                content: content.into(),
                is_error,
                images,
            }],
        }
    }

    /// 把模型这一轮的文本与工具调用固化成历史消息。
    pub fn from_turn(turn: &AssistantTurn) -> Self {
        let mut blocks = Vec::new();
        if !turn.text.is_empty() {
            blocks.push(MessageBlock::Text(turn.text.clone()));
        }
        for call in &turn.tool_calls {
            blocks.push(MessageBlock::ToolUse {
                id: call.id.clone(),
                name: call.name.clone(),
                input: call.input.clone(),
            });
        }
        Self { role: ChatRole::Assistant, blocks }
    }
}

/// 模型请求的一次工具调用。
#[derive(Debug, Clone)]
pub struct ToolCall {
    /// 调用 ID。
    pub id: String,
    /// 工具名。
    pub name: String,
    /// 已解析的参数对象。
    pub input: Value,
}

/// 令牌用量；上游没给就保持 0。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokenUsage {
    /// 未被缓存命中的输入 token。
    pub input_tokens: u32,
    /// 输出 token。
    pub output_tokens: u32,
    /// 命中提示词缓存的输入 token；上游不返回缓存明细时为 0。
    pub cached_input_tokens: u32,
}

impl From<TokenUsage> for ai_core::budget::TokenUsage {
    fn from(value: TokenUsage) -> Self {
        Self {
            input_tokens: value.input_tokens,
            output_tokens: value.output_tokens,
            cached_input_tokens: value.cached_input_tokens,
        }
    }
}

/// 模型一轮回复的聚合结果。
#[derive(Debug, Clone)]
pub struct AssistantTurn {
    /// 正文文本，可能为空（纯工具调用）。
    pub text: String,
    /// 本轮请求的所有工具调用。
    pub tool_calls: Vec<ToolCall>,
    /// 令牌用量。
    pub usage: TokenUsage,
    /// 上游结束原因，例如 `stop`、`tool_calls`。
    pub stop_reason: Option<String>,
}
