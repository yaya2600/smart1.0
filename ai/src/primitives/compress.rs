//! 摘要压缩：把“之前的对话摘要”压进固定预算内。
//!
//! 借鉴 claw-code 的 `runtime/src/summary_compression.rs`：
//! <https://github.com/ultraworkers/claw-code>，MIT 许可，参考提交 `8aab1d4`。
//!
//! 为什么需要它：每轮压缩都会生成一份新摘要，而新摘要通常自带上一份摘要。
//! 如果不做归一化与去重，摘要的“层数 × 每条开销”会逐轮复利增长，
//! 最终把上下文窗口吃干净。这里的做法是：
//! 1. 折叠行内空白，按行去重（大小写不敏感）；
//! 2. 先保高优先级行（结论、当前工作、待办等），再补细节行；
//! 3. 超预算时追加一条省略提示，让模型知道“这里丢过东西”，而不是假装完整。
//!
//! 纯函数、无 IO、无全局状态，便于在 teamserver / master 任意一侧复用。

use std::collections::BTreeSet;

/// 默认摘要字符上限：约等于 300 个中文 token，够放结论与待办。
const DEFAULT_MAX_CHARS: usize = 1_200;
/// 默认摘要行数上限：压缩的是“提纲”，不是原文。
const DEFAULT_MAX_LINES: usize = 24;
/// 单行字符上限：防止某一行工具输出把整个预算吃光。
const DEFAULT_MAX_LINE_CHARS: usize = 160;
/// 高优先级行的判定上限（0..=3 四档），数值越小越先保留。
/// 低于该优先级的行才允许为省略提示腾位置。
const NOTICE_SACRIFICE_PRIORITY: usize = 2;
const PRIORITY_LEVELS: usize = 4;
/// 省略提示里“还有 N 行没展示”的前缀。
const OMISSION_PREFIX: &str = "- … ";
/// 截断标记，同时兼作“这一行被截过”的可视信号。
const ELLIPSIS: char = '…';
/// 视为“核心细节”的固定前缀：这些行承载任务状态，丢了模型就会跑偏。
const CORE_DETAIL_PREFIXES: [&str; 8] = [
    "- Scope:",
    "- Current work:",
    "- Pending work:",
    "- Key files referenced:",
    "- Tools mentioned:",
    "- Recent user requests:",
    "- Previously compacted context:",
    "- Newly compacted context:",
];
/// 被视为“摘要标题”的两种写法。
const SUMMARY_HEADERS: [&str; 2] = ["Summary:", "Conversation summary:"];
/// 二级列表前缀，优先级低于一级列表。
const NESTED_BULLET: &str = "  - ";

/// 摘要压缩预算。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SummaryBudget {
    /// 压缩后允许的最大字符数（按 `char` 计数，不是字节）。
    pub max_chars: usize,
    /// 压缩后允许的最大行数。
    pub max_lines: usize,
    /// 单行允许的最大字符数，超出用省略号截断。
    pub max_line_chars: usize,
}

impl Default for SummaryBudget {
    fn default() -> Self {
        Self {
            max_chars: DEFAULT_MAX_CHARS,
            max_lines: DEFAULT_MAX_LINES,
            max_line_chars: DEFAULT_MAX_LINE_CHARS,
        }
    }
}

impl SummaryBudget {
    /// 构造预算；三个值都允许调小，用于测试或更紧的上下文。
    #[must_use]
    pub const fn new(max_chars: usize, max_lines: usize, max_line_chars: usize) -> Self {
        Self { max_chars, max_lines, max_line_chars }
    }

    /// 预算是否小到无法输出任何内容（任一维度为 0 即视为不可用）。
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.max_chars == 0 || self.max_lines == 0
    }
}

/// 压缩结果：既要给出正文，也要给出可审计的统计。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompressedSummary {
    /// 压缩后的摘要正文，行之间用 `\n` 分隔。
    pub summary: String,
    /// 压缩前字符数。
    pub original_chars: usize,
    /// 压缩后字符数。
    pub compressed_chars: usize,
    /// 压缩前行数。
    pub original_lines: usize,
    /// 压缩后行数（含省略提示行）。
    pub compressed_lines: usize,
    /// 因重复被丢掉的行数。
    pub removed_duplicate_lines: usize,
    /// 因预算被省略的行数。
    pub omitted_lines: usize,
    /// 正文是否与原始输入（去首尾空白后）不同。
    pub truncated: bool,
}

impl CompressedSummary {
    /// 是否发生了任何形式的信息丢失，供调用方决定要不要降级告警。
    #[must_use]
    pub const fn lost_information(&self) -> bool {
        self.removed_duplicate_lines > 0 || self.omitted_lines > 0
    }
}

/// 按给定预算压缩摘要。
///
/// 预算为 0、或输入没有有效行时返回空摘要，并把原始行数记入 `omitted_lines`，
/// 而不是 panic——调用方拿到的是“这次真的没内容可用”的事实。
#[must_use]
pub fn compress_summary(summary: &str, budget: SummaryBudget) -> CompressedSummary {
    let original_chars = summary.chars().count();
    let original_lines = summary.lines().count();

    let normalized = normalize_lines(summary, budget.max_line_chars);
    if normalized.lines.is_empty() || budget.is_empty() {
        return CompressedSummary {
            summary: String::new(),
            original_chars,
            compressed_chars: 0,
            original_lines,
            compressed_lines: 0,
            removed_duplicate_lines: normalized.removed_duplicate_lines,
            omitted_lines: normalized.lines.len(),
            truncated: original_chars > 0,
        };
    }

    let selected = select_line_indexes(&normalized.lines, budget);
    let mut kept: Vec<String> =
        selected.iter().map(|index| normalized.lines[*index].clone()).collect();

    // 选行算法可能因为“第一行就超预算”而一行都选不中；
    // 这时至少保留第一行的截断版，避免输出空摘要。
    if kept.is_empty() {
        kept.push(truncate_line(&normalized.lines[0], budget.max_chars));
    }

    // 省略提示本身也占预算。claw-code 原版是“放不下就直接丢提示”，
    // 这里改成“宁可少留一行正文，也要让模型知道信息被截断过”，
    // 避免模型把残缺摘要当成全文。
    let mut omitted_lines = normalized.lines.len().saturating_sub(kept.len());
    while omitted_lines > 0 {
        if push_line_within_budget(&mut kept, omission_notice(omitted_lines), budget) {
            break;
        }
        // 只牺牲低优先级行（列表细节/普通句子），核心结论与待办绝不让位：
        // 模型看到“少了 3 行细节”仍能干活，看到“待办被省略”就会跑偏。
        match kept.last() {
            Some(last) if kept.len() > 1 && line_priority(last) >= NOTICE_SACRIFICE_PRIORITY => {
                kept.pop();
                omitted_lines += 1;
            }
            _ => break,
        }
    }

    let compressed = kept.join("\n");
    CompressedSummary {
        compressed_chars: compressed.chars().count(),
        compressed_lines: kept.len(),
        removed_duplicate_lines: normalized.removed_duplicate_lines,
        omitted_lines,
        truncated: compressed != summary.trim(),
        summary: compressed,
        original_chars,
        original_lines,
    }
}

/// 用默认预算压缩，只返回正文；适合调用方不关心统计的场景。
#[must_use]
pub fn compress_summary_text(summary: &str) -> String {
    compress_summary(summary, SummaryBudget::default()).summary
}

/// 多段摘要合并：先拼接，再整体压缩。
///
/// 关键点：**必须整体压缩**。如果只是把上一份摘要原样接到新摘要前面，
/// 摘要深度每轮 +1，很快就会把预算撑爆（claw-code 把这个坑写进了注释）。
#[must_use]
pub fn merge_summaries(previous: Option<&str>, current: &str, budget: SummaryBudget) -> String {
    let joined = match previous {
        Some(previous) if !previous.trim().is_empty() => {
            format!("{}\n{}", previous.trim_end(), current.trim_start())
        }
        _ => current.to_string(),
    };
    compress_summary(&joined, budget).summary
}

/// 归一化后的摘要：行已折叠空白、截断、去重。
#[derive(Debug, Default)]
struct NormalizedSummary {
    /// 保留下来的有效行。
    lines: Vec<String>,
    /// 被去重规则丢掉的行数。
    removed_duplicate_lines: usize,
}

/// 逐行归一化：折叠空白 -> 截断超长行 -> 去重。
///
/// 空行直接跳过：压缩后的摘要不需要靠空行分段，行数就是预算。
fn normalize_lines(summary: &str, max_line_chars: usize) -> NormalizedSummary {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut lines: Vec<String> = Vec::new();
    let mut removed_duplicate_lines = 0usize;

    for raw_line in summary.lines() {
        let collapsed = collapse_inline_whitespace(raw_line);
        if collapsed.is_empty() {
            continue;
        }

        let truncated = truncate_line(&collapsed, max_line_chars);
        if !seen.insert(dedupe_key(&truncated)) {
            removed_duplicate_lines += 1;
            continue;
        }

        lines.push(truncated);
    }

    NormalizedSummary { lines, removed_duplicate_lines }
}

/// 按优先级 0..=3 依次尝试纳入，保证“结论优先于细节”。
///
/// 每次纳入前都用“已选 + 候选”整体试算行数与字符数，
/// 超出预算就跳过这一行，继续看同优先级的下一行。
fn select_line_indexes(lines: &[String], budget: SummaryBudget) -> Vec<usize> {
    let mut selected: BTreeSet<usize> = BTreeSet::new();

    for priority in 0..PRIORITY_LEVELS {
        for (index, line) in lines.iter().enumerate() {
            if selected.contains(&index) || line_priority(line) != priority {
                continue;
            }

            // 先算“假设纳入这一行”的规模，再决定要不要真的纳入。
            let candidate_lines = selected.len().saturating_add(1);
            if candidate_lines > budget.max_lines {
                continue;
            }
            let candidate_chars = selected
                .iter()
                .map(|selected_index| lines[*selected_index].chars().count())
                .sum::<usize>()
                .saturating_add(line.chars().count())
                // 行间换行也算字符：n 行有 n-1 个分隔符。
                .saturating_add(candidate_lines.saturating_sub(1));
            if candidate_chars > budget.max_chars {
                continue;
            }

            selected.insert(index);
        }
    }

    selected.into_iter().collect()
}

/// 在预算内追加一行，返回是否追加成功；放不下时由调用方决定牺牲哪一行。
fn push_line_within_budget(lines: &mut Vec<String>, line: String, budget: SummaryBudget) -> bool {
    let candidate_lines = lines.len().saturating_add(1);
    if candidate_lines > budget.max_lines {
        return false;
    }
    let candidate_chars = lines.iter().map(|line| line.chars().count()).sum::<usize>()
        + line.chars().count()
        + lines.len();
    if candidate_chars <= budget.max_chars {
        lines.push(line);
        return true;
    }
    false
}

/// 单行优先级：0 最高，3 最低。
fn line_priority(line: &str) -> usize {
    if SUMMARY_HEADERS.contains(&line) || is_core_detail(line) {
        0
    } else if is_section_header(line) {
        1
    } else if line.starts_with("- ") || line.starts_with(NESTED_BULLET) {
        2
    } else {
        3
    }
}

/// 是否是承载任务状态的核心细节行。
fn is_core_detail(line: &str) -> bool {
    CORE_DETAIL_PREFIXES.iter().any(|prefix| line.starts_with(prefix))
}

/// 以冒号结尾视为小节标题（如 `- Key timeline:`）。
fn is_section_header(line: &str) -> bool {
    line.ends_with(':')
}

/// “还有 N 行被省略”的提示，保留英文措辞以便与 claw-code 的输出对齐。
fn omission_notice(omitted_lines: usize) -> String {
    format!("{OMISSION_PREFIX}{omitted_lines} additional line(s) omitted.")
}

/// 把连续空白（含制表符）折叠成单个空格，并去掉首尾空白。
fn collapse_inline_whitespace(line: &str) -> String {
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 按字符（而非字节）截断，末尾补省略号；`max_chars` 为 0 表示不限制。
fn truncate_line(line: &str, max_chars: usize) -> String {
    if max_chars == 0 || line.chars().count() <= max_chars {
        return line.to_string();
    }
    if max_chars == 1 {
        return ELLIPSIS.to_string();
    }
    let mut truncated: String = line.chars().take(max_chars - 1).collect();
    truncated.push(ELLIPSIS);
    truncated
}

/// 去重键：大小写不敏感，避免同一句话因大小写变化反复堆积。
fn dedupe_key(line: &str) -> String {
    line.to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapses_whitespace_and_duplicate_lines() {
        let summary = "Conversation summary:\n\n- Scope:   compact   earlier   messages.\n- Scope: compact earlier messages.\n- Current work: update runtime module.\n";
        let result = compress_summary(summary, SummaryBudget::default());

        assert_eq!(result.removed_duplicate_lines, 1);
        assert!(result.summary.contains("- Scope: compact earlier messages."));
        assert!(!result.summary.contains("  compact   earlier"));
    }

    #[test]
    fn keeps_core_lines_when_budget_is_tight() {
        let summary = [
            "Conversation summary:",
            "- Scope: 18 earlier messages compacted.",
            "- Current work: finish summary compression.",
            "- Key timeline:",
            "  - user: asked for a working implementation.",
            "  - assistant: inspected runtime compaction flow.",
            "  - tool: cargo check succeeded.",
        ]
        .join("\n");
        let result = compress_summary(&summary, SummaryBudget::new(120, 3, 80));

        assert!(result.summary.contains("Conversation summary:"));
        assert!(result.summary.contains("- Scope: 18 earlier messages compacted."));
        assert!(result.summary.contains("- Current work: finish summary compression."));
        assert!(result.omitted_lines > 0);
    }

    #[test]
    fn default_helper_only_returns_text() {
        assert_eq!(compress_summary_text("Summary:\n\nA short line."), "Summary:\nA short line.");
    }

    #[test]
    fn zero_budget_yields_empty_summary_without_panicking() {
        let result = compress_summary("Summary:\n- Scope: x", SummaryBudget::new(0, 0, 0));
        assert!(result.summary.is_empty());
        assert_eq!(result.compressed_lines, 0);
        assert_eq!(result.omitted_lines, 2);
        assert!(result.truncated);
    }

    #[test]
    fn blank_input_yields_empty_summary() {
        let result = compress_summary("   \n\n\t\n", SummaryBudget::default());
        assert!(result.summary.is_empty());
        assert_eq!(result.original_lines, 3);
        assert_eq!(result.omitted_lines, 0);
    }

    #[test]
    fn long_lines_are_truncated_by_chars_not_bytes() {
        let long_line = "中".repeat(50);
        let result = compress_summary(&long_line, SummaryBudget::new(1_000, 5, 10));
        // 9 个字符 + 1 个省略号 = 10 个字符。
        assert_eq!(result.summary.chars().count(), 10);
        assert!(result.summary.ends_with(ELLIPSIS));
        assert!(result.truncated);
    }

    #[test]
    fn omission_notice_appears_when_lines_are_dropped() {
        let summary = (0..30).map(|index| format!("- item {index}")).collect::<Vec<_>>().join("\n");
        let result = compress_summary(&summary, SummaryBudget::new(200, 5, 40));
        assert!(result.summary.contains("additional line(s) omitted."));
        assert!(result.omitted_lines > 0);
        // 提示行本身也必须落在预算内，不能靠“超出一点”蒙混过关。
        assert!(result.compressed_lines <= 5);
        assert!(result.compressed_chars <= 200);
    }

    #[test]
    fn merging_does_not_grow_with_summary_depth() {
        // 模拟“每轮都带上一份摘要”的经典膨胀场景：
        // 旧的合并方式会让摘要每轮线性变长，这里要求稳定在预算内。
        let mut summary = "Summary:\n- Scope: start".to_string();
        for round in 0..20 {
            let new_part = format!("- Current work: round {round}\n- Pending work: continue");
            summary = merge_summaries(Some(&summary), &new_part, SummaryBudget::new(300, 8, 60));
            assert!(summary.chars().count() <= 300, "round {round} exceeded budget");
            assert!(summary.lines().count() <= 8, "round {round} exceeded line budget");
        }
    }

    #[test]
    fn merging_with_empty_previous_returns_current() {
        let merged = merge_summaries(None, "- Scope: a", SummaryBudget::default());
        assert_eq!(merged, "- Scope: a");
        let merged = merge_summaries(Some("   "), "- Scope: b", SummaryBudget::default());
        assert_eq!(merged, "- Scope: b");
    }
}
