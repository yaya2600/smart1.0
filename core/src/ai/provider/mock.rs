//! 测试用 mock provider。
//!
//! 完全不联网：按预先编排的脚本逐轮回放文本与工具调用，文本按固定宽度
//! 切片回调，用来验证“流式增量”和“整包返回”两条通道行为一致。生产
//! 配置显式写 `Kind = "mock"` 时同样走这里，便于离线演示与回归。

use std::collections::VecDeque;
use std::sync::Mutex;

use super::ProviderError;
use crate::ai::types::{AssistantTurn, TokenUsage, ToolCall};

/// 回放时每次回调的最大字符数。
///
/// 只用于制造多个增量，不模拟网络抖动；取小值让测试能覆盖“同一段文本
/// 被拆到多个帧”的拼接路径。
const STREAM_CHUNK_CHARS: usize = 8;

/// 脚本里的一轮模型回复。
#[derive(Debug, Clone)]
pub struct MockTurn {
    /// 正文文本，可为空（纯工具调用轮）。
    pub text: String,
    /// 推理文本，可为空；用于验证「思考流」与正文流两条通道各自独立。
    pub reasoning: String,
    /// 本轮请求的工具调用。
    pub tool_calls: Vec<ToolCall>,
    /// 本轮令牌用量。
    pub usage: TokenUsage,
    /// 上游结束原因，例如 `stop` / `tool_calls`。
    pub stop_reason: Option<String>,
}

impl MockTurn {
    /// 纯文本轮。
    pub fn text(text: impl Into<String>, input_tokens: u32, output_tokens: u32) -> Self {
        Self {
            text: text.into(),
            reasoning: String::new(),
            tool_calls: Vec::new(),
            usage: TokenUsage { input_tokens, output_tokens, cached_input_tokens: 0 },
            stop_reason: Some("stop".to_owned()),
        }
    }

    /// 纯工具调用轮。
    pub fn tool(
        name: impl Into<String>,
        id: impl Into<String>,
        input: serde_json::Value,
        input_tokens: u32,
        output_tokens: u32,
    ) -> Self {
        Self {
            text: String::new(),
            reasoning: String::new(),
            tool_calls: vec![ToolCall { id: id.into(), name: name.into(), input }],
            usage: TokenUsage { input_tokens, output_tokens, cached_input_tokens: 0 },
            stop_reason: Some("tool_calls".to_owned()),
        }
    }

    /// 文本 + 多个工具调用轮。
    pub fn with_tools(
        text: impl Into<String>,
        tool_calls: Vec<ToolCall>,
        input_tokens: u32,
        output_tokens: u32,
    ) -> Self {
        Self {
            text: text.into(),
            reasoning: String::new(),
            tool_calls,
            usage: TokenUsage { input_tokens, output_tokens, cached_input_tokens: 0 },
            stop_reason: Some("tool_calls".to_owned()),
        }
    }

    /// 给本轮补一段推理文本，链式写法便于测试里就地编排。
    pub fn with_reasoning(mut self, reasoning: impl Into<String>) -> Self {
        self.reasoning = reasoning.into();
        self
    }
}

/// 线程安全的脚本队列。
pub(crate) struct MockScript {
    /// 按顺序取用的轮次；锁只在取出时持有，不跨 await。
    turns: Mutex<VecDeque<MockTurn>>,
}

impl MockScript {
    /// 用固定轮次构造脚本。
    pub(crate) fn new(turns: Vec<MockTurn>) -> Self {
        Self { turns: Mutex::new(turns.into()) }
    }

    /// 取出下一轮并回放文本增量。
    ///
    /// 脚本用尽返回 [`ProviderError::Empty`]，调用方按普通 provider 失败处理，
    /// 不会静默返回空回复。
    pub(crate) fn next(
        &self,
        on_text: &mut (dyn FnMut(&str) + Send),
        on_reasoning: &mut (dyn FnMut(&str) + Send),
    ) -> Result<AssistantTurn, ProviderError> {
        let turn = self
            .turns
            .lock()
            .map_err(|_| ProviderError::Stream("mock 脚本锁已中毒".to_owned()))?
            .pop_front();
        let Some(turn) = turn else {
            return Err(ProviderError::Empty);
        };
        // 真实 provider 里推理先于正文到达，这里保持同样顺序。
        if !turn.reasoning.is_empty() {
            for chunk in chunks(&turn.reasoning, STREAM_CHUNK_CHARS) {
                on_reasoning(chunk);
            }
        }
        if !turn.text.is_empty() {
            for chunk in chunks(&turn.text, STREAM_CHUNK_CHARS) {
                on_text(chunk);
            }
        }
        Ok(AssistantTurn {
            text: turn.text,
            tool_calls: turn.tool_calls,
            usage: turn.usage,
            stop_reason: turn.stop_reason,
        })
    }
}

/// 按字符切分，避免把多字节字符从中间切开。
fn chunks(text: &str, width: usize) -> Vec<&str> {
    if text.is_empty() || width == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut start = 0;
    let mut count = 0;
    for (index, _) in text.char_indices() {
        if count == width {
            out.push(&text[start..index]);
            start = index;
            count = 0;
        }
        count += 1;
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 增量回调必须能拼回完整正文，且轮次按脚本顺序消费。
    #[test]
    fn script_replays_text_in_chunks() {
        let script = MockScript::new(vec![MockTurn::text("你好，世界！", 10, 4)]);
        let mut seen = String::new();
        let turn = script.next(&mut |text| seen.push_str(text), &mut |_| {}).expect("第一轮应存在");
        assert_eq!(seen, turn.text);
        assert_eq!(turn.usage.input_tokens, 10);
        assert!(script.next(&mut |_| {}, &mut |_| {}).is_err(), "脚本用尽必须报错");
    }

    /// 工具参数原样回放，不被序列化再反序列化改写。
    #[test]
    fn script_replays_tool_calls_verbatim() {
        let script = MockScript::new(vec![MockTurn::tool(
            "agent_exec",
            "call-1",
            json!({ "agent": 42, "command": "whoami" }),
            12,
            6,
        )]);
        let turn = script.next(&mut |_| {}, &mut |_| {}).expect("轮次应存在");
        assert_eq!(turn.tool_calls.len(), 1);
        assert_eq!(turn.tool_calls[0].input["command"], json!("whoami"));
    }
}
