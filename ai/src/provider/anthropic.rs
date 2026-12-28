//! Anthropic Messages 协议（`POST /v1/messages`）。
//!
//! 与 OpenAI 的差异：system 是顶层字段、工具结果放在 user 消息的
//! `tool_result` 块里、流事件用 `content_block_*` 命名。

use std::collections::BTreeMap;

use futures_util::StreamExt;
use serde_json::{Value, json};

use super::{ProviderConfig, ProviderError, SseDecoder, parse_retry_after_ms, status_error};
use crate::context_bridge::DYNAMIC_SYSTEM_BOUNDARY;
use crate::types::{
    AssistantTurn, ChatMessage, MessageBlock, TokenUsage, ToolCall, ToolDefinition,
};

/// 默认根路径后缀。
const MESSAGES_PATH: &str = "/messages";
/// Anthropic 要求的协议版本头。
const ANTHROPIC_VERSION: &str = "2023-06-01";
/// Prompt Caching 临时缓存标记值。
const CACHE_CONTROL_EPHEMERAL: &str = "ephemeral";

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
    let mut enable_cache = true;
    let mut body = build_body(config, model, system, messages, tools, forced, enable_cache);

    let mut response = http
        .post(&url)
        .header("x-api-key", &config.api_key)
        .header("anthropic-version", ANTHROPIC_VERSION)
        .json(&body)
        .send()
        .await?;

    // 兼容降级：部分第三方代理不接受 tool_choice=any 或 cache_control 块格式，
    // 收到 400 时逐步降级重试，最多两次，不影晌正常上游。
    if forced && response.status().as_u16() == 400 {
        let detail = response.text().await.unwrap_or_default();
        tracing::warn!(detail = %detail, "上游不接受 tool_choice=any，降级为自动选择重试");
        forced = false;
        body = build_body(config, model, system, messages, tools, forced, enable_cache);
        response = http
            .post(&url)
            .header("x-api-key", &config.api_key)
            .header("anthropic-version", ANTHROPIC_VERSION)
            .json(&body)
            .send()
            .await?;
    }

    if enable_cache && response.status().as_u16() == 400 {
        let detail = response.text().await.unwrap_or_default();
        tracing::warn!(detail = %detail, "上游不接受 cache_control，降级为普通请求体重试");
        enable_cache = false;
        body = build_body(config, model, system, messages, tools, forced, enable_cache);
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
        let retry_after_ms = parse_retry_after_ms(response.headers());
        let text = response.text().await.unwrap_or_default();
        return Err(status_error(status.as_u16(), retry_after_ms, &text));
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
///
/// 合并相邻同角色消息以兼容旧存档中连续多条 `tool_result` 的 `user` 消息；
/// 开启 `enable_cache` 时为稳定 system 前缀、最后一个工具定义及最后一条消息末尾块
/// 挂载 Anthropic Prompt Caching 断点。
fn build_body(
    config: &ProviderConfig,
    model: &str,
    system: &str,
    messages: &[ChatMessage],
    tools: &[ToolDefinition],
    force_tool_use: bool,
    enable_cache: bool,
) -> Value {
    let mut wire_messages: Vec<Value> = Vec::new();
    for message in messages {
        let role = match message.role {
            crate::types::ChatRole::User => "user",
            crate::types::ChatRole::Assistant => "assistant",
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
        // Anthropic 要求 user / assistant 严格交替；相邻同角色消息合并内容块，
        // 既兜底旧会话存档，也防止多工具结果拆条触发 400。
        if let Some(last) = wire_messages.last_mut()
            && last.get("role").and_then(Value::as_str) == Some(role)
            && let Some(existing) = last.get_mut("content").and_then(Value::as_array_mut)
        {
            existing.extend(content);
            continue;
        }
        wire_messages.push(json!({ "role": role, "content": content }));
    }

    if enable_cache
        && let Some(last_msg) = wire_messages.last_mut()
        && let Some(blocks) = last_msg.get_mut("content").and_then(Value::as_array_mut)
        && let Some(last_block) = blocks.last_mut()
        && let Some(obj) = last_block.as_object_mut()
    {
        obj.insert("cache_control".to_owned(), json!({ "type": CACHE_CONTROL_EPHEMERAL }));
    }

    let mut body = json!({
        "model": model,
        "max_tokens": config.max_tokens,
        "messages": wire_messages,
        "stream": true,
    });

    if !system.trim().is_empty() {
        if enable_cache {
            body["system"] = build_cached_system(system);
        } else {
            body["system"] = json!(system);
        }
    }

    if !tools.is_empty() {
        let mut wire_tools: Vec<Value> = tools
            .iter()
            .map(|tool| {
                json!({
                    "name": tool.name,
                    "description": tool.description.clone(),
                    "input_schema": tool.input_schema,
                })
            })
            .collect();
        if enable_cache
            && let Some(last_tool) = wire_tools.last_mut()
            && let Some(obj) = last_tool.as_object_mut()
        {
            obj.insert("cache_control".to_owned(), json!({ "type": CACHE_CONTROL_EPHEMERAL }));
        }
        body["tools"] = Value::Array(wire_tools);
        if force_tool_use {
            body["tool_choice"] = json!({ "type": "any" });
        }
    }

    body
}

/// 将 system 文本按稳定前缀 / 动态尾段切分为 Anthropic 块数组，仅对稳定前缀挂缓存断点。
fn build_cached_system(system: &str) -> Value {
    if let Some((stable, dynamic)) = system.split_once(DYNAMIC_SYSTEM_BOUNDARY) {
        let mut blocks = Vec::with_capacity(2);
        if !stable.trim().is_empty() {
            blocks.push(json!({
                "type": "text",
                "text": stable,
                "cache_control": { "type": CACHE_CONTROL_EPHEMERAL },
            }));
        }
        if !dynamic.trim().is_empty() {
            blocks.push(json!({
                "type": "text",
                "text": dynamic,
            }));
        }
        if !blocks.is_empty() {
            return Value::Array(blocks);
        }
    }
    json!([{
        "type": "text",
        "text": system,
        "cache_control": { "type": CACHE_CONTROL_EPHEMERAL },
    }])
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
    let raw_input = usage.and_then(|u| u.get("input_tokens")).and_then(Value::as_u64).unwrap_or(0);
    let cache_creation = usage
        .and_then(|u| u.get("cache_creation_input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    Ok(AssistantTurn {
        text,
        tool_calls,
        usage: TokenUsage {
            input_tokens: raw_input.saturating_add(cache_creation) as u32,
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
    use crate::provider::ProviderKind;
    use crate::types::ToolImage;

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
        let body = build_body(&config(), "claude-test", "", &messages, &[], false, false);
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
        let body = build_body(&config(), "claude-test", "", &messages, &[], false, false);
        let block = &body["messages"][0]["content"][0];
        assert!(block["content"].is_string(), "无图时 content 必须是字符串");
    }

    /// 相邻多条 user 工具结果必须合并为单条 user 消息，避免 Anthropic 报 400。
    #[test]
    fn consecutive_user_tool_results_are_merged() {
        let messages = vec![
            ChatMessage::tool_result("call_1", "r1", false),
            ChatMessage::tool_result("call_2", "r2", false),
        ];
        let body = build_body(&config(), "claude-test", "", &messages, &[], false, false);
        let wire_messages = body["messages"].as_array().expect("messages 必须是数组");
        assert_eq!(wire_messages.len(), 1, "连续 user 消息必须合并为一条");
        let blocks = wire_messages[0]["content"].as_array().expect("content 必须是数组");
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["tool_use_id"], json!("call_1"));
        assert_eq!(blocks[1]["tool_use_id"], json!("call_2"));
    }

    /// 启用缓存时：稳定 system 前缀、最后一个 tool 与末尾消息块均挂 cache_control，动态尾段不挂。
    #[test]
    fn prompt_caching_marks_stable_system_last_tool_and_last_message() {
        let system = format!("静态规则{DYNAMIC_SYSTEM_BOUNDARY}动态 agent 列表");
        let tools = vec![
            ToolDefinition {
                name: "t1".to_owned(),
                description: "d1".to_owned(),
                input_schema: json!({"type": "object"}),
            },
            ToolDefinition {
                name: "t2".to_owned(),
                description: "d2".to_owned(),
                input_schema: json!({"type": "object"}),
            },
        ];
        let messages = vec![ChatMessage::user_text("你好")];
        let body = build_body(&config(), "claude-test", &system, &messages, &tools, false, true);

        let sys_blocks = body["system"].as_array().expect("启用缓存时 system 应为块数组");
        assert_eq!(sys_blocks.len(), 2);
        assert_eq!(sys_blocks[0]["text"], json!("静态规则"));
        assert_eq!(sys_blocks[0]["cache_control"], json!({"type": "ephemeral"}));
        assert_eq!(sys_blocks[1]["text"], json!("动态 agent 列表"));
        assert!(sys_blocks[1].get("cache_control").is_none());

        assert!(body["tools"][0].get("cache_control").is_none());
        assert_eq!(body["tools"][1]["cache_control"], json!({"type": "ephemeral"}));
        assert_eq!(
            body["messages"][0]["content"][0]["cache_control"],
            json!({"type": "ephemeral"})
        );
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
