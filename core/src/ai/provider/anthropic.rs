//! Anthropic Messages 协议（`POST /v1/messages`）。
//!
//! 与 OpenAI 的差异：system 是顶层字段、工具结果放在 user 消息的
//! `tool_result` 块里、流事件用 `content_block_*` 命名。

use std::collections::BTreeMap;

use futures_util::StreamExt;
use serde_json::{Value, json};

use super::{ProviderConfig, ProviderError, SseDecoder, status_error};
use crate::ai::types::{
    AssistantTurn, ChatMessage, MessageBlock, TokenUsage, ToolCall, ToolDefinition,
};

/// 默认根路径后缀。
const MESSAGES_PATH: &str = "/messages";
/// Anthropic 要求的协议版本头。
const ANTHROPIC_VERSION: &str = "2023-06-01";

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
    let mut forced = force_tool_use;
    let mut body = build_body(config, model, system, messages, tools, forced);

    let mut response = http
        .post(&url)
        .header("x-api-key", &config.api_key)
        .header("anthropic-version", ANTHROPIC_VERSION)
        .json(&body)
        .send()
        .await?;

    if forced && response.status().as_u16() == 400 {
        let detail = response.text().await.unwrap_or_default();
        tracing::warn!(detail = %detail, "上游不接受 tool_choice=any，降级为自动选择重试");
        forced = false;
        body = build_body(config, model, system, messages, tools, forced);
        response = http
            .post(&url)
            .header("x-api-key", &config.api_key)
            .header("anthropic-version", ANTHROPIC_VERSION)
            .json(&body)
            .send()
            .await?;
    }

    let status = response.status();
    if !status.is_success() {
        let text = response.text().await.unwrap_or_default();
        return Err(status_error(status.as_u16(), &text));
    }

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
    if trimmed.ends_with(MESSAGES_PATH) {
        trimmed.to_owned()
    } else {
        format!("{trimmed}{MESSAGES_PATH}")
    }
}

/// 构造请求体。
fn build_body(
    config: &ProviderConfig,
    model: &str,
    system: &str,
    messages: &[ChatMessage],
    tools: &[ToolDefinition],
    force_tool_use: bool,
) -> Value {
    let mut wire_messages: Vec<Value> = Vec::new();
    for message in messages {
        let role = match message.role {
            crate::ai::types::ChatRole::User => "user",
            crate::ai::types::ChatRole::Assistant => "assistant",
        };
        // 逐块转换成 Anthropic 线格式；空内容的消息整条跳过（见下方 continue）。
        let mut content: Vec<Value> = Vec::with_capacity(message.blocks.len());
        for block in &message.blocks {
            let value = match block {
                MessageBlock::Text(text) => json!({ "type": "text", "text": text }),
                MessageBlock::ToolUse { id, name, input } => json!({
                    "type": "tool_use",
                    "id": id,
                    "name": name,
                    "input": input,
                }),
                MessageBlock::ToolResult { tool_use_id, content: text, is_error, images } => {
                    if images.is_empty() {
                        // 无图片时保持字符串形式，避免多包一层数组。
                        json!({
                            "type": "tool_result",
                            "tool_use_id": tool_use_id,
                            "content": text,
                            "is_error": is_error,
                        })
                    } else {
                        // Anthropic 的 tool_result.content 支持块数组：文本 + base64 图片。
                        let mut blocks = vec![json!({ "type": "text", "text": text })];
                        for image in images {
                            blocks.push(json!({
                                "type": "image",
                                "source": {
                                    "type": "base64",
                                    "media_type": image.mime_type,
                                    "data": image.data,
                                }
                            }));
                        }
                        json!({
                            "type": "tool_result",
                            "tool_use_id": tool_use_id,
                            "content": blocks,
                            "is_error": is_error,
                        })
                    }
                }
            };
            content.push(value);
        }
        if content.is_empty() {
            continue;
        }
        wire_messages.push(json!({ "role": role, "content": content }));
    }

    let mut body = json!({
        "model": model,
        "max_tokens": config.max_tokens,
        "messages": wire_messages,
        "stream": true,
    });

    if !system.trim().is_empty() {
        body["system"] = json!(system);
    }

    if !tools.is_empty() {
        let wire_tools: Vec<Value> = tools
            .iter()
            .map(|tool| {
                json!({
                    "name": tool.name,
                    "description": tool.description.clone(),
                    "input_schema": tool.input_schema,
                })
            })
            .collect();
        body["tools"] = Value::Array(wire_tools);
        if force_tool_use {
            body["tool_choice"] = json!({ "type": "any" });
        }
    }

    body
}

/// 流式聚合状态。
#[derive(Debug, Default)]
struct Accumulator {
    /// 已收到的正文。
    text: String,
    /// 按 content block index 聚合的工具调用。
    calls: BTreeMap<u32, PartialCall>,
    /// 令牌用量。
    usage: TokenUsage,
    /// 上游给的结束原因。
    stop_reason: Option<String>,
}

/// 单个工具调用的分片缓冲。
#[derive(Debug, Default)]
struct PartialCall {
    /// 调用 ID。
    id: String,
    /// 函数名。
    name: String,
    /// 参数 JSON 字符串。
    arguments: String,
}

impl Accumulator {
    /// 处理一个 SSE JSON 帧。
    fn apply(
        &mut self,
        payload: &str,
        on_text: &mut (dyn FnMut(&str) + Send),
        on_reasoning: &mut (dyn FnMut(&str) + Send),
    ) -> Result<(), ProviderError> {
        let value: Value = serde_json::from_str(payload)
            .map_err(|error| ProviderError::Stream(format!("JSON 无效：{error}")))?;

        match value.get("type").and_then(Value::as_str).unwrap_or_default() {
            "error" => {
                let detail = value.get("error").cloned().unwrap_or(Value::Null);
                return Err(ProviderError::Stream(format!("上游报错：{detail}")));
            }
            "message_start" => {
                if let Some(usage) = value.get("message").and_then(|message| message.get("usage")) {
                    let input = usage.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                    let cache_creation = usage
                        .get("cache_creation_input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let cache_read =
                        usage.get("cache_read_input_tokens").and_then(Value::as_u64).unwrap_or(0);
                    self.usage.input_tokens = input.saturating_add(cache_creation) as u32;
                    self.usage.cached_input_tokens = cache_read as u32;
                    self.usage.output_tokens =
                        usage.get("output_tokens").and_then(Value::as_u64).unwrap_or(0) as u32;
                }
            }
            "content_block_start" => {
                let index = value.get("index").and_then(Value::as_u64).unwrap_or(0) as u32;
                let Some(block) = value.get("content_block") else {
                    return Ok(());
                };
                match block.get("type").and_then(Value::as_str).unwrap_or_default() {
                    "tool_use" => {
                        let entry = self.calls.entry(index).or_default();
                        entry.id =
                            block.get("id").and_then(Value::as_str).unwrap_or_default().to_owned();
                        entry.name = block
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        // 非流式形状会直接带完整 input；流式这里通常是 {}。
                        if let Some(input) = block.get("input")
                            && input.as_object().is_some_and(|object| !object.is_empty())
                        {
                            entry.arguments = input.to_string();
                        }
                    }
                    "text" => {
                        if let Some(text) = block.get("text").and_then(Value::as_str)
                            && !text.is_empty()
                        {
                            self.text.push_str(text);
                            on_text(text);
                        }
                    }
                    _ => {}
                }
            }
            "content_block_delta" => {
                let index = value.get("index").and_then(Value::as_u64).unwrap_or(0) as u32;
                let Some(delta) = value.get("delta") else {
                    return Ok(());
                };
                match delta.get("type").and_then(Value::as_str).unwrap_or_default() {
                    "text_delta" => {
                        if let Some(text) = delta.get("text").and_then(Value::as_str)
                            && !text.is_empty()
                        {
                            self.text.push_str(text);
                            on_text(text);
                        }
                    }
                    "input_json_delta" => {
                        if let Some(partial) = delta.get("partial_json").and_then(Value::as_str) {
                            self.calls.entry(index).or_default().arguments.push_str(partial);
                        }
                    }
                    // 思考块增量：只在开启 extended thinking 时出现。
                    // 我们不改请求体去主动开启，只做「上游给了就展示」。
                    "thinking_delta" => {
                        if let Some(text) = delta.get("thinking").and_then(Value::as_str)
                            && !text.is_empty()
                        {
                            on_reasoning(text);
                        }
                    }
                    _ => {}
                }
            }
            "message_delta" => {
                if let Some(reason) = value
                    .get("delta")
                    .and_then(|delta| delta.get("stop_reason"))
                    .and_then(Value::as_str)
                {
                    self.stop_reason = Some(reason.to_owned());
                }
                if let Some(usage) = value.get("usage") {
                    if let Some(output) = usage.get("output_tokens").and_then(Value::as_u64) {
                        self.usage.output_tokens = output as u32;
                    }
                    if let Some(cache_read) =
                        usage.get("cache_read_input_tokens").and_then(Value::as_u64)
                    {
                        self.usage.cached_input_tokens = cache_read as u32;
                    }
                }
            }
            _ => {}
        }

        Ok(())
    }

    /// 收尾：把分片转成最终结果。
    fn finish(self) -> Result<AssistantTurn, ProviderError> {
        if self.text.is_empty() && self.calls.is_empty() {
            return Err(ProviderError::Empty);
        }
        let mut tool_calls = Vec::with_capacity(self.calls.len());
        for (index, call) in self.calls {
            if call.name.is_empty() {
                return Err(ProviderError::Stream(format!("工具调用 #{index} 缺少函数名")));
            }
            let input = if call.arguments.trim().is_empty() {
                json!({})
            } else {
                serde_json::from_str(&call.arguments).map_err(|error| {
                    ProviderError::Stream(format!(
                        "工具 `{}` 参数不是合法 JSON：{error}",
                        call.name
                    ))
                })?
            };
            tool_calls.push(ToolCall { id: call.id, name: call.name, input });
        }
        Ok(AssistantTurn {
            text: self.text,
            tool_calls,
            usage: self.usage,
            stop_reason: self.stop_reason,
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

    let mut text = String::new();
    let mut tool_calls = Vec::new();
    if let Some(blocks) = value.get("content").and_then(Value::as_array) {
        for block in blocks {
            match block.get("type").and_then(Value::as_str).unwrap_or_default() {
                "text" => {
                    if let Some(chunk) = block.get("text").and_then(Value::as_str) {
                        text.push_str(chunk);
                    }
                }
                "tool_use" => {
                    let name =
                        block.get("name").and_then(Value::as_str).unwrap_or_default().to_owned();
                    tool_calls.push(ToolCall {
                        id: block.get("id").and_then(Value::as_str).unwrap_or_default().to_owned(),
                        name,
                        input: block.get("input").cloned().unwrap_or_else(|| json!({})),
                    });
                }
                _ => {}
            }
        }
    }

    if text.is_empty() && tool_calls.is_empty() {
        return Err(ProviderError::Empty);
    }

    let usage = value.get("usage");
    Ok(AssistantTurn {
        text,
        tool_calls,
        usage: TokenUsage {
            input_tokens: usage
                .and_then(|usage| usage.get("input_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32,
            output_tokens: usage
                .and_then(|usage| usage.get("output_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32,
            // Anthropic 把缓存命中单独放在 cache_read_input_tokens；
            // 未启用提示词缓存时该字段缺省，按 0 处理。
            cached_input_tokens: usage
                .and_then(|usage| usage.get("cache_read_input_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32,
        },
        stop_reason: value.get("stop_reason").and_then(Value::as_str).map(str::to_owned),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::provider::ProviderKind;
    use crate::ai::types::ToolImage;

    /// 测试用配置：只填构造请求体必需的字段。
    fn config() -> ProviderConfig {
        ProviderConfig {
            kind: ProviderKind::Anthropic,
            base_url: "https://api.anthropic.com".to_owned(),
            api_key: "test".to_owned(),
            max_tokens: 1024,
        }
    }

    /// 带图片的工具结果必须翻译成 content 块数组，图片走 base64 source。
    #[test]
    fn tool_result_with_image_uses_content_blocks() {
        let image = ToolImage { mime_type: "image/jpeg".to_owned(), data: "AAAA".to_owned() };
        let messages = vec![ChatMessage::tool_result_with_images(
            "call_1",
            "{\"ok\":true}",
            false,
            vec![image],
        )];
        let body = build_body(&config(), "claude-test", "", &messages, &[], false);
        let block = &body["messages"][0]["content"][0];
        assert_eq!(block["type"], json!("tool_result"));
        let content = block["content"].as_array().expect("应翻译成块数组");
        assert_eq!(content[0]["type"], json!("text"));
        assert_eq!(content[1]["type"], json!("image"));
        assert_eq!(content[1]["source"]["type"], json!("base64"));
        assert_eq!(content[1]["source"]["media_type"], json!("image/jpeg"));
        assert_eq!(content[1]["source"]["data"], json!("AAAA"));
    }

    /// 没有图片时保持字符串，避免多包一层数组破坏兼容性。
    #[test]
    fn tool_result_without_image_stays_string() {
        let messages = vec![ChatMessage::tool_result("call_2", "done", false)];
        let body = build_body(&config(), "claude-test", "", &messages, &[], false);
        let block = &body["messages"][0]["content"][0];
        assert!(block["content"].is_string(), "无图时 content 必须是字符串");
    }

    /// 流式 SSE `message_start` 中的 `cache_read_input_tokens` 与 `cache_creation_input_tokens` 必须进入 usage。
    #[test]
    fn streaming_accumulator_parses_cache_read_tokens() {
        let mut acc = Accumulator::default();
        let mut on_text = |_: &str| {};
        let mut on_reasoning = |_: &str| {};
        acc.apply(
            r#"{"type":"message_start","message":{"usage":{"input_tokens":120,"cache_creation_input_tokens":30,"cache_read_input_tokens":450,"output_tokens":5}}}"#,
            &mut on_text,
            &mut on_reasoning,
        )
        .expect("message_start 应解析成功");
        acc.apply(
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":"ok"}}"#,
            &mut on_text,
            &mut on_reasoning,
        )
        .expect("文本块应解析成功");
        acc.apply(
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":42}}"#,
            &mut on_text,
            &mut on_reasoning,
        )
        .expect("message_delta 应解析成功");

        let turn = acc.finish().expect("流式收尾应成功");
        assert_eq!(turn.usage.input_tokens, 150, "input_tokens 应包含 cache_creation_input_tokens");
        assert_eq!(turn.usage.cached_input_tokens, 450, "必须解析 cache_read_input_tokens");
        assert_eq!(turn.usage.output_tokens, 42);
    }
}
