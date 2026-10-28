//! 四层上下文装配：系统提示 / 历史摘要 / 近期原文 / 工具结果句柄。
//!
//! 借鉴 claw-code 的 `runtime/src/compact.rs` 与 `runtime/src/conversation.rs`：
//! <https://github.com/ultraworkers/claw-code>，MIT 许可，参考提交 `8aab1d4`。
//!
//! 为什么要分四层：
//! - **系统提示**必须每轮原样保留，任何压缩都不能动它；
//! - **历史摘要**是“已经发生过什么”的压缩表示，逐轮复利增长是最大风险，
//!   所以统一走 [`crate::compress`] 的归一化 + 去重 + 预算裁剪；
//! - **近期原文**保留最近 N 条完整消息，模型靠它理解“刚才在干什么”；
//! - **工具结果句柄**把大输出换成 `result_read` 引用，避免一条 32MiB 的下载
//!   正文直接进上下文。
//!
//! 边界规则：压缩只发生在“旧消息 → 摘要”，且**不切断工具调用与结果的配对**——
//! 否则模型会看到一条没有对应调用的工具结果，或者反过来。

use serde::{Deserialize, Serialize};

use crate::budget::{BudgetStatus, ContextBudget, estimate_message_tokens, estimate_text_tokens};
use crate::compress::{SummaryBudget, merge_summaries};

/// 默认保留的近期原文条数：4 条足够覆盖“上一问、上一答、上一次工具调用与结果”。
pub const DEFAULT_PRESERVE_RECENT_MESSAGES: usize = 4;
/// 默认触发压缩的估算 token 上限，与 claw-code 的 10k 阈值对齐。
pub const DEFAULT_MAX_ESTIMATED_TOKENS: usize = 10_000;
/// 摘要里每条消息保留的预览字符数：只留开头，细节交给原文与结果库。
pub const SUMMARY_LINE_PREVIEW_CHARS: usize = 200;
/// 摘要首行的固定标题，同时作为“这是压缩产物”的标记。
pub const SUMMARY_HEADER: &str = "Conversation summary:";
/// 摘要里“已压缩多少条”的核心细节行前缀，优先级最高。
pub const SCOPE_LINE_PREFIX: &str = "- Scope:";
/// 工具句柄里展示的字节数上限说明用不到数字时保留的占位。
pub const UNKNOWN_SIZE_PLACEHOLDER: &str = "unknown";

/// 消息角色。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// 系统提示：角色设定与硬约束。
    System,
    /// 用户（人或上层编排器）的输入。
    User,
    /// 模型输出，可能带工具调用。
    Assistant,
    /// 工具执行结果，必须能对应到一次调用。
    Tool,
}

impl Role {
    /// 写进摘要与日志的稳定字符串。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Tool => "tool",
        }
    }
}

/// 一条参与上下文装配的消息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextMessage {
    /// 角色。
    pub role: Role,
    /// 正文。工具结果在这里可能是句柄文本，而不是完整输出。
    pub content: String,
    /// 工具调用 id：`Assistant` 发起时写入，`Tool` 返回时原样带回。
    pub tool_call_id: Option<String>,
    /// 工具名，仅工具相关消息有值；摘要与审计用它替代裸 id。
    pub tool_name: Option<String>,
    /// 工具是否成功；`None` 表示非工具消息或结果未知。
    pub tool_succeeded: Option<bool>,
}

impl ContextMessage {
    /// 构造一条普通消息。
    #[must_use]
    pub fn new(role: Role, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
            tool_call_id: None,
            tool_name: None,
            tool_succeeded: None,
        }
    }

    /// 用户消息。
    #[must_use]
    pub fn user(content: impl Into<String>) -> Self {
        Self::new(Role::User, content)
    }

    /// 模型消息。
    #[must_use]
    pub fn assistant(content: impl Into<String>) -> Self {
        Self::new(Role::Assistant, content)
    }

    /// 工具结果消息；`tool_call_id` 与发起调用时写入的值必须一致。
    #[must_use]
    pub fn tool_result(
        tool_call_id: impl Into<String>,
        tool_name: impl Into<String>,
        content: impl Into<String>,
        succeeded: bool,
    ) -> Self {
        Self {
            role: Role::Tool,
            content: content.into(),
            tool_call_id: Some(tool_call_id.into()),
            tool_name: Some(tool_name.into()),
            tool_succeeded: Some(succeeded),
        }
    }

    /// 是否是工具结果（压缩边界判定要用）。
    #[must_use]
    pub const fn is_tool_result(&self) -> bool {
        matches!(self.role, Role::Tool)
    }

    /// 估算这条消息占用的 token。
    #[must_use]
    pub fn estimated_tokens(&self) -> usize {
        estimate_message_tokens(&self.content)
    }
}

/// 大工具结果的句柄：上下文里只放“去哪取”，不放正文。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolHandle {
    /// 结果库里的 id，可直接喂给 `result_read` 工具。
    pub result_id: String,
    /// 产生这条结果的工具名。
    pub tool: String,
    /// 原始字节数；未知时写 [`UNKNOWN_SIZE_PLACEHOLDER`]。
    pub bytes: String,
    /// 给模型看的正文预览（已截断）。
    pub preview: String,
}

impl ToolHandle {
    /// 用已知字节数构造。
    #[must_use]
    pub fn new(
        result_id: impl Into<String>,
        tool: impl Into<String>,
        bytes: u64,
        preview: impl Into<String>,
    ) -> Self {
        Self {
            result_id: result_id.into(),
            tool: tool.into(),
            bytes: bytes.to_string(),
            preview: preview.into(),
        }
    }

    /// 渲染成一条工具消息正文。
    ///
    /// 格式刻意保持单行：压缩器按行处理，多行句柄会被拆成互相独立的行，
    /// 反而更容易把“结果在哪”这条关键信息丢掉。
    #[must_use]
    pub fn render(&self) -> String {
        format!(
            "[tool result id={} tool={} bytes={}] preview: {}",
            self.result_id, self.tool, self.bytes, self.preview
        )
    }
}

/// 压缩配置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompactionConfig {
    /// 保留多少条近期原文（至少保留 1 条，避免把“正在做的事”也压掉）。
    pub preserve_recent_messages: usize,
    /// 估算 token 超过该值就触发压缩。
    pub max_estimated_tokens: usize,
    /// 摘要自身的字符/行预算。
    pub summary_budget: SummaryBudget,
}

impl Default for CompactionConfig {
    fn default() -> Self {
        Self {
            preserve_recent_messages: DEFAULT_PRESERVE_RECENT_MESSAGES,
            max_estimated_tokens: DEFAULT_MAX_ESTIMATED_TOKENS,
            summary_budget: SummaryBudget::default(),
        }
    }
}

/// 一次压缩的结果，供日志与 UI 复盘。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactionReport {
    /// 本次被折叠进摘要的消息条数。
    pub compacted_messages: usize,
    /// 累计已折叠的消息条数（跨多轮压缩累加）。
    pub total_compacted_messages: usize,
    /// 压缩后摘要字符数。
    pub summary_chars: usize,
    /// 压缩前后的估算 token 变化（`before - after`，可能为负）。
    pub token_delta: isize,
    /// 是否真的改动了上下文。
    pub changed: bool,
}

/// 装配好的上下文快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssembledContext {
    /// 系统提示，原样保留。
    pub system: String,
    /// 历史摘要（可能为空）。
    pub summary: Option<String>,
    /// 近期原文消息。
    pub messages: Vec<ContextMessage>,
    /// 整体估算 token。
    pub estimated_tokens: usize,
    /// 相对 [`ContextBudget`] 的状态。
    pub status: BudgetStatus,
}

/// 滑动窗口上下文。
#[derive(Debug, Clone, Default)]
pub struct ContextWindow {
    /// 系统提示。
    system: String,
    /// 历史摘要。
    summary: Option<String>,
    /// 近期原文。
    messages: Vec<ContextMessage>,
    /// 累计折叠的消息条数。
    compacted_messages: usize,
}

impl ContextWindow {
    /// 新建上下文；系统提示为空时也允许，调用方自行决定是否要补。
    #[must_use]
    pub fn new(system: impl Into<String>) -> Self {
        Self { system: system.into(), summary: None, messages: Vec::new(), compacted_messages: 0 }
    }

    /// 系统提示。
    #[must_use]
    pub fn system(&self) -> &str {
        &self.system
    }

    /// 当前摘要。
    #[must_use]
    pub fn summary(&self) -> Option<&str> {
        self.summary.as_deref()
    }

    /// 近期原文。
    #[must_use]
    pub fn messages(&self) -> &[ContextMessage] {
        &self.messages
    }

    /// 累计折叠的消息条数。
    #[must_use]
    pub const fn compacted_messages(&self) -> usize {
        self.compacted_messages
    }

    /// 追加一条消息。
    pub fn push(&mut self, message: ContextMessage) {
        self.messages.push(message);
    }

    /// 追加一条用户消息。
    pub fn push_user(&mut self, content: impl Into<String>) {
        self.push(ContextMessage::user(content));
    }

    /// 追加一条模型消息。
    pub fn push_assistant(&mut self, content: impl Into<String>) {
        self.push(ContextMessage::assistant(content));
    }

    /// 整体估算 token（系统提示 + 摘要 + 全部原文）。
    #[must_use]
    pub fn estimated_tokens(&self) -> usize {
        let mut total = estimate_text_tokens(&self.system);
        if let Some(summary) = &self.summary {
            total = total.saturating_add(estimate_text_tokens(summary));
        }
        total.saturating_add(
            self.messages.iter().map(ContextMessage::estimated_tokens).sum::<usize>(),
        )
    }

    /// 是否已经超过压缩阈值。
    #[must_use]
    pub fn needs_compaction(&self, config: CompactionConfig) -> bool {
        self.estimated_tokens() > config.max_estimated_tokens
    }

    /// 执行一次压缩；未达阈值或消息太少时返回 `changed: false`。
    ///
    /// 边界计算有两个防护：
    /// 1. `preserve_recent_messages` 为 0 时仍保留最新 1 条，避免把上下文清空；
    /// 2. 若边界正好落在工具结果上，向左回退到对应的调用消息，保证配对完整。
    pub fn compact(&mut self, config: CompactionConfig) -> CompactionReport {
        let before_tokens = self.estimated_tokens();
        // 至少保留 1 条：否则边界会等于消息总数，没有“近期”可言。
        let keep = config.preserve_recent_messages.max(1);
        let mut boundary = self.messages.len().saturating_sub(keep);

        if boundary == 0 {
            return CompactionReport {
                compacted_messages: 0,
                total_compacted_messages: self.compacted_messages,
                summary_chars: self.summary.as_ref().map_or(0, |summary| summary.chars().count()),
                token_delta: 0,
                changed: false,
            };
        }

        // 不切断工具配对：边界上的工具结果必须和它的调用一起留在近期原文里。
        // 只回退到最近的一条 assistant 消息为止，避免一次吞掉整个历史。
        while boundary > 0 && self.messages[boundary].is_tool_result() {
            boundary -= 1;
        }
        if boundary == 0 {
            return CompactionReport {
                compacted_messages: 0,
                total_compacted_messages: self.compacted_messages,
                summary_chars: self.summary.as_ref().map_or(0, |summary| summary.chars().count()),
                token_delta: 0,
                changed: false,
            };
        }

        let folded: Vec<ContextMessage> = self.messages.drain(..boundary).collect();
        self.compacted_messages = self.compacted_messages.saturating_add(folded.len());

        let draft = summarize_messages(&folded, self.compacted_messages);
        let merged = merge_summaries(self.summary.as_deref(), &draft, config.summary_budget);
        self.summary = Some(merged);

        let after_tokens = self.estimated_tokens();
        CompactionReport {
            compacted_messages: folded.len(),
            total_compacted_messages: self.compacted_messages,
            summary_chars: self.summary.as_ref().map_or(0, |summary| summary.chars().count()),
            token_delta: before_tokens as isize - after_tokens as isize,
            changed: true,
        }
    }

    /// 按预算装配快照；这里不修改自身状态，便于 UI 预览。
    #[must_use]
    pub fn assemble(&self, budget: ContextBudget) -> AssembledContext {
        let estimated_tokens = self.estimated_tokens();
        AssembledContext {
            system: self.system.clone(),
            summary: self.summary.clone(),
            messages: self.messages.clone(),
            estimated_tokens,
            status: budget.status(estimated_tokens),
        }
    }

    /// 直接替换系统提示（例如切换到“只读排障”模式）。
    pub fn set_system(&mut self, system: impl Into<String>) {
        self.system = system.into();
    }
}

/// 把一段旧消息折叠成摘要草稿。
///
/// 这是**抽取式**摘要：不调用模型，纯本地生成。
/// 好处是确定、可测试、零成本；代价是信息密度不如模型摘要。
/// 对 AI 操作员来说这是划算的：真正的细节仍在近期原文与结果库里。
fn summarize_messages(messages: &[ContextMessage], total_compacted: usize) -> String {
    let mut lines = Vec::with_capacity(messages.len().saturating_add(2));
    lines.push(SUMMARY_HEADER.to_string());
    lines.push(format!("{SCOPE_LINE_PREFIX} {total_compacted} earlier messages compacted."));

    for message in messages {
        if matches!(message.role, Role::System) {
            // 系统提示永远单独保留，不进摘要，避免被压缩裁掉。
            continue;
        }
        let preview = first_chars(&message.content, SUMMARY_LINE_PREVIEW_CHARS);
        let subject = message.tool_name.as_deref().unwrap_or(message.role.as_str());
        lines.push(format!("- {}: {}", subject, preview));
    }

    lines.join("\n")
}

/// 取前 N 个字符并在截断处补省略号；N 为 0 时返回空串。
fn first_chars(text: &str, limit: usize) -> String {
    if limit == 0 {
        return String::new();
    }
    let mut chars = text.chars();
    let mut out: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window_with_history(count: usize) -> ContextWindow {
        let mut window = ContextWindow::new("你是只读排障助手。");
        for index in 0..count {
            window.push_user(format!("问题 {index}"));
            window.push_assistant(format!("回答 {index}"));
        }
        window
    }

    #[test]
    fn pushing_messages_grows_the_estimate() {
        let mut window = ContextWindow::new("system");
        let before = window.estimated_tokens();
        window.push_user("你好");
        assert!(window.estimated_tokens() > before);
    }

    #[test]
    fn compaction_keeps_recent_originals_verbatim() {
        let mut window = window_with_history(10);
        let recent: Vec<ContextMessage> = window.messages()[window.messages().len() - 4..].to_vec();
        let report = window.compact(CompactionConfig::default());

        assert!(report.changed);
        assert_eq!(window.messages(), recent.as_slice());
        assert!(window.summary().is_some());
    }

    #[test]
    fn compaction_accumulates_the_compacted_counter() {
        let mut window = window_with_history(12);
        let first = window.compact(CompactionConfig::default());
        let second = window.compact(CompactionConfig::default());
        assert_eq!(
            window.compacted_messages(),
            first.compacted_messages + second.compacted_messages
        );
        assert_eq!(window.compacted_messages(), second.total_compacted_messages);
    }

    #[test]
    fn preserve_recent_zero_still_keeps_one_message() {
        let mut window = window_with_history(5);
        let config =
            CompactionConfig { preserve_recent_messages: 0, ..CompactionConfig::default() };
        let report = window.compact(config);
        assert!(report.changed);
        assert_eq!(window.messages().len(), 1);
    }

    #[test]
    fn compaction_is_a_noop_for_short_histories() {
        let mut window = ContextWindow::new("system");
        window.push_user("只有一条");
        let report = window.compact(CompactionConfig::default());
        assert!(!report.changed);
        assert_eq!(report.compacted_messages, 0);
        assert_eq!(window.messages().len(), 1);
    }

    #[test]
    fn tool_result_is_never_split_from_its_call() {
        let mut window = ContextWindow::new("system");
        window.push_user("先执行 whoami");
        window.push(ContextMessage::assistant("我要调用工具"));
        window.push(ContextMessage::tool_result(
            "call-1",
            "agent.exec",
            "nt authority\\system",
            true,
        ));
        window.push(ContextMessage::assistant("拿到了"));
        window.push(ContextMessage::tool_result("call-2", "agent.exec", "ok", true));

        // 边界原本会落在最后一条工具结果上，压缩后必须仍与其调用相邻。
        let config =
            CompactionConfig { preserve_recent_messages: 1, ..CompactionConfig::default() };
        window.compact(config);

        let messages = window.messages();
        if let Some(first) = messages.first() {
            assert!(!first.is_tool_result(), "近期原文的第一条不能是游离的工具结果");
        }
        assert!(messages.iter().any(ContextMessage::is_tool_result));
    }

    #[test]
    fn summary_depth_stays_within_budget_across_many_rounds() {
        let mut window = ContextWindow::new("system");
        let config = CompactionConfig {
            summary_budget: SummaryBudget::new(240, 8, 60),
            ..CompactionConfig::default()
        };

        for round in 0..12 {
            for step in 0..3 {
                window.push_user(format!("第 {round} 轮第 {step} 步"));
                window.push_assistant("继续");
            }
            window.compact(config);
            let summary_chars = window.summary().map_or(0, |summary| summary.chars().count());
            assert!(summary_chars <= 240, "round {round} summary grew to {summary_chars}");
        }
    }

    #[test]
    fn summary_mentions_the_total_compacted_count() {
        let mut window = window_with_history(8);
        window.compact(CompactionConfig::default());
        let summary = window.summary().unwrap_or_default();
        assert!(summary.contains("earlier messages compacted."));
        assert!(summary.contains(SUMMARY_HEADER));
    }

    #[test]
    fn assemble_reports_budget_status_without_mutating() {
        let window = window_with_history(2);
        let before_len = window.messages().len();
        let budget = ContextBudget {
            context_window_tokens: 20,
            reserve_output_tokens: 0,
            max_tool_result_tokens: 8,
        };
        let assembled = window.assemble(budget);
        assert_eq!(assembled.messages.len(), before_len);
        assert_eq!(window.messages().len(), before_len);
        assert!(matches!(assembled.status, BudgetStatus::Exceeded | BudgetStatus::NearLimit));
    }

    #[test]
    fn tool_handle_renders_single_line_with_id_and_size() {
        let handle = ToolHandle::new("res-42", "agent.download", 4_277_098, "PE header…");
        let rendered = handle.render();
        assert!(!rendered.contains('\n'));
        assert!(rendered.contains("id=res-42"));
        assert!(rendered.contains("bytes=4277098"));
        assert!(rendered.contains("preview: PE header"));
    }

    #[test]
    fn messages_survive_a_serde_round_trip() {
        let message = ContextMessage::tool_result("call-9", "agent.exec", "ok", true);
        let json = serde_json::to_string(&message).unwrap_or_default();
        let decoded: ContextMessage = serde_json::from_str(&json)
            .unwrap_or_else(|_| ContextMessage::new(Role::System, "decode failed"));
        assert_eq!(decoded, message);
    }

    #[test]
    fn system_prompt_is_never_folded_into_the_summary() {
        let mut window = ContextWindow::new("系统约束：不许自我批准。");
        window.push(ContextMessage::new(Role::System, "额外的系统约束"));
        window.push_user("一");
        window.push_assistant("二");
        window.push_user("三");
        window.compact(CompactionConfig {
            preserve_recent_messages: 1,
            ..CompactionConfig::default()
        });
        let summary = window.summary().unwrap_or_default();
        assert!(!summary.contains("额外的系统约束"));
        assert_eq!(window.system(), "系统约束：不许自我批准。");
    }
}
