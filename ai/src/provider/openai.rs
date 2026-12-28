//! OpenAI 兼容协议（`POST /chat/completions`）。
//!
//! DeepSeek、通义千问兼容模式、Ollama、vLLM 等都用这套请求/响应形状。
//! 请求固定 `stream: true`；若上游忽略该字段直接返回完整 JSON，也能回退解析。

use std::collections::BTreeMap;

use futures_util::StreamExt;
use serde_json::{Value, json};

use super::{ProviderConfig, ProviderError, SseDecoder, parse_retry_after_ms, status_error};
use crate::types::{
    AssistantTurn, ChatMessage, MessageBlock, TokenUsage, ToolCall, ToolDefinition,
};

/// 默认根路径后缀。
const CHAT_PATH: &str = "/chat/completions";

/// 发起一轮请求并聚合结果。
/// 回调参数由上游统一传入；打包成结构体只会把参数搬运一遍，这里直接放行。
#[allow(clippy::too_many_arguments)]
pub(super) async fn complete(
    http: &reqwest::Client,
    config: &ProviderConfig,
    model: &str,
    system: &str,
    messages: &[ChatMessage],
    tools: &[ToolDefinition],
    force_tool_use: bool,
    on_text: &mut (dyn FnMut(&str) + Send),
    on_reasoning: &mut (dyn FnMut(&str) + Send),
) -> Result<AssistantTurn, ProviderError> {
    let url = endpoint(&config.base_url);
    // 首轮遇到明确动作指令时强制模型调用工具；同时请求流式末尾附带 usage，
    // 便于精确触发费用闸门与 token 估算校准。部分兼容网关遇到不支持的字段会回 400，
    // 下面按字段逐步降级重试，保证兼容性不倒退。
    let mut tool_choice = if force_tool_use { "required" } else { "auto" };
    let mut include_stream_usage = true;
    let mut body =
        build_body(config, model, system, messages, tools, tool_choice, include_stream_usage);

    let mut response = http.post(&url).bearer_auth(&config.api_key).json(&body).send().await?;

    if tool_choice == "required" && response.status().as_u16() == 400 {
        let detail = response.text().await.unwrap_or_default();
        tracing::warn!(
            detail = %detail,
            "上游不支持 tool_choice=required，降级为 auto 重试"
        );
        tool_choice = "auto";
        body =
            build_body(config, model, system, messages, tools, tool_choice, include_stream_usage);
        response = http.post(&url).bearer_auth(&config.api_key).json(&body).send().await?;
    }

    if include_stream_usage && response.status().as_u16() == 400 {
        let detail = response.text().await.unwrap_or_default();
        tracing::warn!(
            detail = %detail,
            "上游不支持 stream_options.include_usage，去掉该字段重试"
        );
        include_stream_usage = false;
        body =
            build_body(config, model, system, messages, tools, tool_choice, include_stream_usage);
        response = http.post(&url).bearer_auth(&config.api_key).json(&body).send().await?;
    }

    let status = response.status();
    if !status.is_success() {
        let retry_after_ms = parse_retry_after_ms(response.headers());
        let text = response.text().await.unwrap_or_default();
        return Err(status_error(status.as_u16(), retry_after_ms, &text));
    }

    // 上游可能忽略 stream 字段；按 Content-Type 判断，缺省当流处理。
    let is_stream = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_none_or(|value| value.contains("text/event-stream"));

    if !is_stream {
        let text = response.text().await?;
        return parse_full_response(&text);
    }

    let mut decoder = SseDecoder::new();
    let mut accumulator = Accumulator::default();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        for payload in decoder.push(&chunk) {
            accumulator.apply(&payload, on_text, on_reasoning)?;
        }
    }
    for payload in decoder.finish() {
        accumulator.apply(&payload, on_text, on_reasoning)?;
    }
    accumulator.finish()
}

/// 拼出完整 URL；若用户已经把完整路径写进 base_url 就不重复追加。
fn endpoint(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.ends_with(CHAT_PATH) { trimmed.to_owned() } else { format!("{trimmed}{CHAT_PATH}") }
}

/// 构造请求体。
fn build_body(
    config: &ProviderConfig,
    model: &str,
    system: &str,
    messages: &[ChatMessage],
    tools: &[ToolDefinition],
    tool_choice: &str,
    include_stream_usage: bool,
) -> Value {
    let mut wire_messages: Vec<Value> = Vec::new();
    if !system.trim().is_empty() {
        wire_messages.push(json!({ "role": "system", "content": system }));
    }
    for message in messages {
        wire_messages.extend(translate_message(message));
    }

    let mut body = json!({
        "model": model,
        "messages": wire_messages,
        "max_tokens": config.max_tokens,
        "stream": true,
    });
    if include_stream_usage {
        body["stream_options"] = json!({ "include_usage": true });
    }

    if !tools.is_empty() {
        let wire_tools: Vec<Value> = tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "function": {
                        "name": tool.name,
                        "description": tool.description.clone(),
                        "parameters": tool.input_schema,
                    }
                })
            })
            .collect();
        body["tools"] = Value::Array(wire_tools);
        body["tool_choice"] = json!(tool_choice);
    }

    body
}

/// 把一条中立消息翻译成 OpenAI 的 0..n 条消息。
fn translate_message(message: &ChatMessage) -> Vec<Value> {
    match message.role {
        crate::types::ChatRole::Assistant => {
            let mut text = String::new();
            let mut tool_calls: Vec<Value> = Vec::new();
            for block in &message.blocks {
                match block {
                    MessageBlock::Text(value) => text.push_str(value),
                    MessageBlock::ToolUse { id, name, input } => tool_calls.push(json!({
                        "id": id,
                        "type": "function",
                        "function": {
                            "name": name,
                            "arguments": input.to_string(),
                        }
                    })),
                    MessageBlock::ToolResult { .. } => {}
                }
            }
            if text.is_empty() && tool_calls.is_empty() {
                return Vec::new();
            }
            let mut wire = json!({ "role": "assistant" });
            if !text.is_empty() {
                wire["content"] = json!(text);
            } else {
                // 纯工具调用的 assistant 消息必须显式给 null，否则部分上游报 400。
                wire["content"] = Value::Null;
            }
            if !tool_calls.is_empty() {
                wire["tool_calls"] = Value::Array(tool_calls);
            }
            vec![wire]
        }
        crate::types::ChatRole::User => message
            .blocks
            .iter()
            .filter_map(|block| match block {
                MessageBlock::Text(value) => Some(json!({ "role": "user", "content": value })),
                MessageBlock::ToolResult { tool_use_id, content, is_error, images } => {
                    // OpenAI 没有 is_error 字段；错误信息直接拼进文本。
                    let body =
                        if *is_error { format!("ERROR: {content}") } else { content.clone() };
                    if images.is_empty() {
                        // 没有图片时保持纯字符串，兼容那些不接受 content 数组的上游。
                        Some(json!({
                            "role": "tool",
                            "tool_call_id": tool_use_id,
                            "content": body,
                        }))
                    } else {
                        // 有图片时 content 必须是块数组：文本 + data URL 图片。
                        let mut parts = vec![json!({ "type": "text", "text": body })];
                        for image in images {
                            parts.push(json!({
                                "type": "image_url",
                                "image_url": {
                                    "url": format!(
                                        "data:{};base64,{}",
                                        image.mime_type, image.data
                                    )
                                }
                            }));
                        }
                        Some(json!({
                            "role": "tool",
                            "tool_call_id": tool_use_id,
                            "content": parts,
                        }))
                    }
                }
                MessageBlock::ToolUse { .. } => None,
            })
            .collect(),
    }
}

/// 流式聚合状态。
#[derive(Debug, Default)]
pub(super) struct Accumulator {
    /// 已收到的正文。
    text: String,
    /// 按 index 聚合的工具调用分片。
    calls: BTreeMap<u32, PartialCall>,
    /// 令牌用量。
    usage: TokenUsage,
    /// 上游给的结束原因。
    finish_reason: Option<String>,
}

/// 单个工具调用的分片缓冲。
#[derive(Debug, Default)]
struct PartialCall {
    /// 调用 ID，由上游第一片给出。
    id: String,
    /// 函数名。
    name: String,
    /// 参数 JSON 字符串，分多片拼接。
    arguments: String,
}

impl Accumulator {
    /// 处理一个 SSE JSON 帧。
    pub(super) fn apply(
        &mut self,
        payload: &str,
        on_text: &mut (dyn FnMut(&str) + Send),
        on_reasoning: &mut (dyn FnMut(&str) + Send),
    ) -> Result<(), ProviderError> {
        let value: Value = serde_json::from_str(payload)
            .map_err(|error| ProviderError::Stream(format!("JSON 无效：{error}")))?;

        if let Some(error) = value.get("error") {
            return Err(ProviderError::Stream(format!("上游报错：{error}")));
        }

        if let Some(usage) = value.get("usage").filter(|usage| usage.is_object()) {
            self.usage = read_usage(usage);
        }

        let Some(choice) = value.get("choices").and_then(|choices| choices.get(0)) else {
            // 纯 usage 帧没有 choices，正常跳过。
            return Ok(());
        };

        if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
            self.finish_reason = Some(reason.to_owned());
        }

        let Some(delta) = choice.get("delta") else {
            return Ok(());
        };

        if let Some(content) = delta.get("content").and_then(Value::as_str)
            && !content.is_empty()
        {
            self.text.push_str(content);
            on_text(content);
        }

        // 推理增量：各家网关字段不统一，三种常见形态都兼容。
        // 只回调给界面展示，绝不并入 self.text —— 思考过程不是正文。
        if let Some(reasoning) = delta.get("reasoning_content").and_then(Value::as_str)
            && !reasoning.is_empty()
        {
            on_reasoning(reasoning);
        }
        if let Some(reasoning) = delta.get("reasoning").and_then(Value::as_str)
            && !reasoning.is_empty()
        {
            on_reasoning(reasoning);
        }
        // OpenRouter 形状：reasoning_details 是对象数组，文本在 text 字段。
        if let Some(details) = delta.get("reasoning_details").and_then(Value::as_array) {
            for detail in details {
                if let Some(text) = detail.get("text").and_then(Value::as_str)
                    && !text.is_empty()
                {
                    on_reasoning(text);
                }
            }
        }

        if let Some(tool_calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for call in tool_calls {
                let index = call.get("index").and_then(Value::as_u64).unwrap_or(0) as u32;
                let entry = self.calls.entry(index).or_default();
                if let Some(id) = call.get("id").and_then(Value::as_str)
                    && !id.is_empty()
                {
                    entry.id = id.to_owned();
                }
                if let Some(function) = call.get("function") {
                    if let Some(name) = function.get("name").and_then(Value::as_str)
                        && !name.is_empty()
                    {
                        entry.name = name.to_owned();
                    }
                    if let Some(arguments) = function.get("arguments").and_then(Value::as_str) {
                        entry.arguments.push_str(arguments);
                    }
                }
            }
        }

        Ok(())
    }

    /// 收尾：把分片转成最终结果。
    pub(super) fn finish(self) -> Result<AssistantTurn, ProviderError> {
        if self.text.is_empty() && self.calls.is_empty() {
            return Err(ProviderError::Empty);
        }
        let mut tool_calls = Vec::with_capacity(self.calls.len());
        for (index, call) in self.calls {
            if call.name.is_empty() {
                return Err(ProviderError::Stream(format!("工具调用 #{index} 缺少函数名")));
            }
            let arguments = if call.arguments.trim().is_empty() {
                json!({})
            } else {
                serde_json::from_str(&call.arguments).map_err(|error| {
                    ProviderError::Stream(format!(
                        "工具 `{}` 参数不是合法 JSON：{error}",
                        call.name
                    ))
                })?
            };
            tool_calls.push(ToolCall { id: call.id, name: call.name, input: arguments });
        }
        Ok(AssistantTurn {
            text: self.text,
            tool_calls,
            usage: self.usage,
            stop_reason: self.finish_reason,
        })
    }
}

/// 非流式完整响应解析。
fn parse_full_response(body: &str) -> Result<AssistantTurn, ProviderError> {
    let value: Value = serde_json::from_str(body)
        .map_err(|error| ProviderError::Stream(format!("响应 JSON 无效：{error}")))?;
    if let Some(error) = value.get("error") {
        return Err(ProviderError::Stream(format!("上游报错：{error}")));
    }
    let message = value
        .get("choices")
        .and_then(|choices| choices.get(0))
        .and_then(|choice| choice.get("message"))
        .ok_or_else(|| ProviderError::Stream("响应缺少 choices[0].message".to_owned()))?;

    let text = message.get("content").and_then(Value::as_str).unwrap_or_default().to_owned();

    let mut tool_calls = Vec::new();
    if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
        for (index, call) in calls.iter().enumerate() {
            let name = call
                .get("function")
                .and_then(|function| function.get("name"))
                .and_then(Value::as_str)
                .ok_or_else(|| ProviderError::Stream(format!("工具调用 #{index} 缺少函数名")))?;
            let arguments = call
                .get("function")
                .and_then(|function| function.get("arguments"))
                .and_then(Value::as_str)
                .unwrap_or("{}");
            let input = if arguments.trim().is_empty() {
                json!({})
            } else {
                serde_json::from_str(arguments).map_err(|error| {
                    ProviderError::Stream(format!("工具 `{name}` 参数不是合法 JSON：{error}"))
                })?
            };
            tool_calls.push(ToolCall {
                id: call.get("id").and_then(Value::as_str).unwrap_or_default().to_owned(),
                name: name.to_owned(),
                input,
            });
        }
    }

    if text.is_empty() && tool_calls.is_empty() {
        return Err(ProviderError::Empty);
    }

    Ok(AssistantTurn {
        text,
        tool_calls,
        usage: value.get("usage").map(read_usage).unwrap_or_default(),
        stop_reason: value
            .get("choices")
            .and_then(|choices| choices.get(0))
            .and_then(|choice| choice.get("finish_reason"))
            .and_then(Value::as_str)
            .map(str::to_owned),
    })
}

/// 读取 OpenAI 风格的 usage。
///
/// OpenAI 的 `prompt_tokens` **包含**缓存命中的部分，而本地
/// [`TokenUsage::input_tokens`] 的契约是「未被缓存命中的输入 token」。
/// 直接照抄会让预算闸门把同一批 token 算两遍（输入 + 缓存），提前打满；
/// 这里减掉缓存明细，与 Anthropic 口径对齐。减到负数时按 0 处理，
/// 避免个别网关给出不自洽的数字。
fn read_usage(value: &Value) -> TokenUsage {
    let prompt_tokens = value.get("prompt_tokens").and_then(Value::as_u64).unwrap_or(0) as u32;
    // 缓存命中放在 prompt_tokens_details.cached_tokens；没有该字段的供应商按 0 处理。
    let cached_input_tokens = value
        .get("prompt_tokens_details")
        .and_then(|details| details.get("cached_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    TokenUsage {
        input_tokens: prompt_tokens.saturating_sub(cached_input_tokens),
        output_tokens: value.get("completion_tokens").and_then(Value::as_u64).unwrap_or(0) as u32,
        cached_input_tokens,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::ProviderKind;
    use crate::types::ToolImage;

    /// 测试用配置：只填构造请求体必需的字段。
    fn config() -> ProviderConfig {
        ProviderConfig {
            kind: ProviderKind::OpenAi,
            base_url: "https://api.openai.com/v1".to_owned(),
            api_key: "test".to_owned(),
            max_tokens: 1024,
        }
    }

    /// 带图片的工具结果必须翻译成数组：文本块 + data URL 图片块。
    ///
    /// 注意：部分 OpenAI 兼容网关拒绝 `role:"tool"` 的数组 content。
    /// 这里选择数组是 OpenAI 官方 schema 的写法；若遇到拒绝，备选方案是
    /// 把图片拆成紧随其后的独立 `role:"user"` 消息。
    #[test]
    fn tool_result_with_image_uses_content_array() {
        let image = ToolImage { mime_type: "image/jpeg".to_owned(), data: "AAAA".to_owned() };
        let messages = vec![ChatMessage::tool_result_with_images(
            "call_1",
            "{\"ok\":true}",
            false,
            vec![image],
        )];
        let body = build_body(&config(), "gpt-test", "", &messages, &[], "auto", true);
        let wire = &body["messages"][0];
        assert_eq!(wire["role"], json!("tool"));
        assert_eq!(wire["tool_call_id"], json!("call_1"));
        assert_eq!(body["stream_options"], json!({ "include_usage": true }));
        let parts = wire["content"].as_array().expect("有图时 content 必须是数组");
        assert_eq!(parts[0]["type"], json!("text"));
        assert_eq!(parts[1]["type"], json!("image_url"));
        let url = parts[1]["image_url"]["url"].as_str().expect("url 必须是字符串");
        assert!(url.starts_with("data:image/jpeg;base64,"), "图片必须是 data URL：{url}");
        assert!(url.ends_with("AAAA"));
    }

    /// 缓存命中的 token 是 prompt_tokens 的子集，不能再加一遍。
    ///
    /// 直接累加会让「输入 + 缓存」双算，预算闸门提前触发；这里断言
    /// `input_tokens` 只包含未命中缓存的 200。
    #[test]
    fn usage_subtracts_cached_tokens_from_prompt() {
        let usage = read_usage(&json!({
            "prompt_tokens": 1000,
            "completion_tokens": 120,
            "prompt_tokens_details": { "cached_tokens": 800 }
        }));
        assert_eq!(usage.input_tokens, 200);
        assert_eq!(usage.cached_input_tokens, 800);
        assert_eq!(usage.output_tokens, 120);
    }

    /// 无缓存明细时保持原值，兼容不返回缓存字段的网关。
    #[test]
    fn usage_without_cache_details_keeps_prompt() {
        let usage = read_usage(&json!({ "prompt_tokens": 300, "completion_tokens": 12 }));
        assert_eq!(usage.input_tokens, 300);
        assert_eq!(usage.cached_input_tokens, 0);
    }

    /// 无图片时保持纯字符串，兼容不接受 content 数组的上游。
    #[test]
    fn tool_result_without_image_stays_string() {
        let messages = vec![ChatMessage::tool_result("call_2", "done", false)];
        let body = build_body(&config(), "gpt-test", "", &messages, &[], "auto", false);
        let wire = &body["messages"][0];
        assert!(wire["content"].is_string(), "无图时 content 必须是字符串");
        assert!(body.get("stream_options").is_none(), "关闭流式 usage 时不应带 stream_options");
    }
}
