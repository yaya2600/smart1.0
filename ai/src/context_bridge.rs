//! 对话历史到 ai-core 上下文预算的桥接层（M2 `.13`）。
//!
//! teamserver 的消息类型是 `ChatMessage { role, blocks }`，ai-core 的
//! `ContextMessage` 是扁平结构。这里不复用 ai-core 的 `ContextWindow`，
//! 因为后者的摘要会变成一条独立消息，插入历史后可能破坏
//! user/assistant 交替；改为把摘要挂到 system 提示尾部，消息本身只做裁剪。
//!
//! 两条硬约束：
//! 1. 裁剪边界不能落在 `ToolResult` 上，否则模型会看到“没有对应调用的结果”；
//! 2. 摘要必须按预算压缩，不能让“压缩”本身把上下文撑大。

use crate::primitives::budget::{estimate_message_tokens, estimate_text_tokens};
use crate::primitives::compress::{SummaryBudget, compress_summary};

use super::types::{ChatMessage, ChatRole, MessageBlock};

/// 摘要标题；作为 system 提示的分节标记。
pub const SUMMARY_SECTION_TITLE: &str = "[历史上下文摘要]";
/// 静态系统提示前缀与动态上下文尾段的分界标记。
///
/// 稳定规则全部放在分界前，动态信息（在线 agent 列表、用户聚焦对象、
/// 检索到的手册/记忆与压缩摘要）一律追加在分界后：
/// 1. OpenAI / DeepSeek 自动前缀缓存能跨轮命中稳定前缀；
/// 2. Anthropic 适配层据此只对稳定前缀挂 `cache_control`，避免每轮变动击穿缓存。
pub const DYNAMIC_SYSTEM_BOUNDARY: &str = "\n<!-- dynamic-context -->\n";
/// 每条被折叠消息在摘要里保留的预览字符数。
pub const SUMMARY_PREVIEW_CHARS: usize = 120;
/// 摘要允许的行数上限。
pub const SUMMARY_MAX_LINES: usize = 200;
/// 摘要单行字符上限。
pub const SUMMARY_MAX_LINE_CHARS: usize = 160;
/// 默认摘要字符预算：上下文预算的 8%。
pub const DEFAULT_SUMMARY_RATIO_PERCENT: usize = 8;
/// 工具参数 JSON 的估算安全系数（百分比）。
///
/// 实测 DeepSeek 分词器对 `{"key":"value"}` 这类紧凑 JSON 切得比普通英文更碎：
/// 1274 字符的 `agent_exec` 参数实测 392 token，原估算 319（比值 0.814）。
/// 按 125% 补足后约 399 token，回到 ±15% 口径内，方向仍是高估。
pub const TOOL_JSON_SAFETY_PERCENT: usize = 125;

/// 单张 `screen_read` 图片的 token 估算值。
///
/// 主流视觉模型按「像素面积 / 750」计费；0.45 缩放的 1080p 截图约
/// 864x486 ≈ 42 万像素，换算约 560 token。这里取 1024 作为保守上界，
/// 宁高不低：低估会让预算判定失效，高估只是提前压缩一点历史。
pub const IMAGE_TOKEN_ESTIMATE: usize = 1024;

/// 一次裁剪的结果。
#[derive(Debug, Clone)]
pub struct CompactedView {
    /// 模型可见的消息（保留近期原文）。
    pub messages: Vec<ChatMessage>,
    /// 被折叠部分生成的摘要；没有折叠时为 `None`。
    pub summary: Option<String>,
    /// 被折叠的消息条数。
    pub dropped: usize,
}

/// 估算一段对话占用的 token。
#[must_use]
pub fn estimate_tokens(system: &str, messages: &[ChatMessage]) -> usize {
    let mut total = estimate_text_tokens(system);
    for message in messages {
        for block in &message.blocks {
            total = total.saturating_add(match block {
                MessageBlock::Text(text) => estimate_message_tokens(text),
                MessageBlock::ToolUse { id, name, input } => {
                    // 工具参数是紧凑 JSON，标点密集，分词器切得比普通英文更碎；
                    // 乘安全系数，避免低估后把请求撑爆。
                    let raw = estimate_message_tokens(&format!("{id}{name}{input}"));
                    raw.saturating_mul(TOOL_JSON_SAFETY_PERCENT) / 100
                }
                MessageBlock::ToolResult { content, images, .. } => {
                    // 图片 token 按张数固定估算；base64 长度只反映压缩率，
                    // 与视觉模型的计费口径无关。
                    let text_tokens = estimate_message_tokens(content);
                    let image_tokens = images.len().saturating_mul(IMAGE_TOKEN_ESTIMATE);
                    text_tokens.saturating_add(image_tokens)
                }
            });
        }
    }
    total
}

/// 计算摘要预算：按上下文窗口比例，至少留 512 字符。
#[must_use]
pub fn summary_budget_chars(context_tokens: usize) -> usize {
    // 1 token 约 4 字符（CJK 更少），这里保守按 3 字符估算。
    let by_ratio = context_tokens.saturating_mul(DEFAULT_SUMMARY_RATIO_PERCENT) / 100 * 3;
    by_ratio.max(512)
}

/// 按预算裁剪历史，返回模型可见视图。
///
/// `keep` 是最少保留的近期消息条数；边界会向前回退到不含孤立工具结果的位置。
#[must_use]
pub fn build_view(messages: &[ChatMessage], keep: usize, summary_chars: usize) -> CompactedView {
    let keep = keep.max(1);
    let boundary = back_off_to_tool_boundary(messages, messages.len().saturating_sub(keep));
    if boundary == 0 {
        return CompactedView { messages: messages.to_vec(), summary: None, dropped: 0 };
    }

    let summary = summarize(&messages[..boundary], summary_chars);
    CompactedView { messages: messages[boundary..].to_vec(), summary, dropped: boundary }
}

/// 消息是否以工具结果开头；用于避免裁剪出孤立结果。
fn starts_with_tool_result(message: &ChatMessage) -> bool {
    matches!(message.blocks.first(), Some(MessageBlock::ToolResult { .. }))
}

/// 消息是否可作为合法对话起点：必须是普通用户消息（`ChatRole::User` 且非 `ToolResult`）。
///
/// Anthropic 拒收以 `assistant` 开头的历史，且 OpenAI / Anthropic 均拒收以孤立
/// `ToolResult` 开头的历史；压缩、硬裁与落盘裁剪必须统一落在这条边界上。
#[must_use]
pub fn is_valid_history_start(message: &ChatMessage) -> bool {
    matches!(message.role, ChatRole::User) && !starts_with_tool_result(message)
}

/// 把「保留区起点」向前回退到合法的用户消息边界（非 `ToolResult`、非 `Assistant`）。
///
/// 上下文压缩与落盘裁剪必须用同一条规则：工具结果离开对应的工具调用或历史以
/// `Assistant` 开头都会导致上游（尤其 Anthropic）直接回 400。`boundary` 超出范围时按末尾处理。
#[must_use]
pub fn back_off_to_tool_boundary(messages: &[ChatMessage], boundary: usize) -> usize {
    if messages.is_empty() {
        return 0;
    }
    let mut boundary = boundary.min(messages.len().saturating_sub(1));
    while boundary > 0 && !is_valid_history_start(&messages[boundary]) {
        boundary -= 1;
    }
    boundary
}

/// 从头部丢弃消息时，向前跳过非法开头（孤立 `ToolResult` 或 `Assistant` 消息），
/// 直到遇到下一个合法的 `User` 起点或到达末尾。
#[must_use]
pub fn skip_orphan_tool_results(messages: &[ChatMessage], mut index: usize) -> usize {
    while index < messages.len() && !is_valid_history_start(&messages[index]) {
        index += 1;
    }
    index
}

/// 把被折叠的消息压成一段有预算的摘要。
fn summarize(dropped: &[ChatMessage], max_chars: usize) -> Option<String> {
    if dropped.is_empty() {
        return None;
    }
    let mut lines: Vec<String> = Vec::new();
    lines.push(format!("- Scope: 已压缩 {} 条较早消息，原文可通过结果句柄回读", dropped.len()));
    for message in dropped {
        let role = match message.role {
            ChatRole::User => "用户",
            ChatRole::Assistant => "助手",
        };
        for block in &message.blocks {
            let line = match block {
                MessageBlock::Text(text) => {
                    format!("- {role}: {}", preview(text, SUMMARY_PREVIEW_CHARS))
                }
                MessageBlock::ToolUse { name, .. } => format!("- {role} 调用工具 {name}"),
                MessageBlock::ToolResult { content, is_error, .. } => {
                    let status = if *is_error { "失败" } else { "成功" };
                    format!("- 工具结果{status}: {}", preview(content, SUMMARY_PREVIEW_CHARS))
                }
            };
            lines.push(line);
        }
    }
    let budget = SummaryBudget::new(max_chars.max(1), SUMMARY_MAX_LINES, SUMMARY_MAX_LINE_CHARS);
    Some(compress_summary(&lines.join("\n"), budget).summary)
}

/// 单行预览：压掉换行，按字符截断。
fn preview(text: &str, max_chars: usize) -> String {
    let flattened: String =
        text.chars().map(|ch| if ch == '\n' || ch == '\r' { ' ' } else { ch }).collect();
    if flattened.chars().count() <= max_chars {
        return flattened;
    }
    let mut out: String = flattened.chars().take(max_chars).collect();
    out.push('…');
    out
}

/// 把摘要拼到 system 提示尾部；没有摘要时原样返回。
#[must_use]
pub fn attach_summary(system: &str, summary: Option<&str>) -> String {
    match summary.map(str::trim).filter(|summary| !summary.is_empty()) {
        None => system.to_owned(),
        Some(summary) => format!("{system}\n\n{SUMMARY_SECTION_TITLE}\n{summary}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 构造一条带工具调用的助手消息。
    fn tool_use(id: &str) -> ChatMessage {
        ChatMessage {
            role: ChatRole::Assistant,
            blocks: vec![MessageBlock::ToolUse {
                id: id.to_owned(),
                name: "agent_exec".to_owned(),
                input: json!({ "agent": "1", "command": "whoami" }),
            }],
        }
    }

    /// 构造一条工具结果消息。
    fn tool_result(id: &str) -> ChatMessage {
        ChatMessage::tool_result(id, "root", false)
    }

    /// 消息足够少时不做任何裁剪。
    #[test]
    fn short_history_is_untouched() {
        let messages = vec![ChatMessage::user_text("hi"), ChatMessage::assistant_text("hello")];
        let view = build_view(&messages, 4, 512);
        assert_eq!(view.dropped, 0);
        assert_eq!(view.messages.len(), 2);
        assert!(view.summary.is_none());
    }

    /// 裁剪边界必须回退到合法的用户消息起点：既不留孤立工具结果，也不以 Assistant 开头。
    #[test]
    fn boundary_never_orphans_tool_result() {
        let messages = vec![
            ChatMessage::user_text("旧任务"),
            ChatMessage::assistant_text("旧答复"),
            ChatMessage::user_text("任务"),
            tool_use("call-1"),
            tool_result("call-1"),
        ];
        // keep=1 时原始边界落在 tool_result 上，必须一路回退到同轮的 User 起点（下标 2），
        // 避免向 Anthropic 发送以 Assistant 开头的消息序列。
        let view = build_view(&messages, 1, 512);
        assert_eq!(view.dropped, 2);
        assert!(is_valid_history_start(&view.messages[0]));
        assert!(matches!(view.messages[0].blocks[0], MessageBlock::Text(ref t) if t == "任务"));
        assert!(matches!(view.messages[1].blocks[0], MessageBlock::ToolUse { .. }));

        // 若全历史只有一轮 User + ToolUse + ToolResult，边界必须回退到 0 完整保留。
        let single_turn =
            vec![ChatMessage::user_text("唯一任务"), tool_use("call-2"), tool_result("call-2")];
        let single_view = build_view(&single_turn, 1, 512);
        assert_eq!(single_view.dropped, 0);
        assert_eq!(single_view.messages.len(), 3);
    }

    /// 工具参数 JSON 带安全系数，避免标点密集时低估。
    #[test]
    fn tool_json_estimate_applies_safety_margin() {
        let message = tool_use("call-1");
        let estimated = estimate_tokens("", std::slice::from_ref(&message));
        let MessageBlock::ToolUse { id, name, input } = &message.blocks[0] else {
            panic!("构造的测试消息必须是工具调用");
        };
        let raw = estimate_message_tokens(&format!("{id}{name}{input}"));
        assert_eq!(estimated, raw.saturating_mul(TOOL_JSON_SAFETY_PERCENT) / 100);
        assert!(estimated > raw);
    }

    /// 摘要挂到 system 尾部，不新增消息。
    #[test]
    fn summary_is_attached_to_system() {
        let messages = vec![
            ChatMessage::user_text("很早以前的任务"),
            ChatMessage::assistant_text("好的"),
            ChatMessage::user_text("现在的任务"),
        ];
        let view = build_view(&messages, 1, 512);
        let system = attach_summary("base", view.summary.as_deref());
        assert!(system.starts_with("base"));
        assert!(system.contains(SUMMARY_SECTION_TITLE));
        assert_eq!(view.messages.len(), 1);
    }
}
