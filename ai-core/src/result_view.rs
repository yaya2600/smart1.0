//! 超长工具结果的“保真压缩视图”。
//!
//! 目标不是把输出压得最短，而是让模型仍然能判断“发生了什么”：
//! - 保留开头：命令、路径、环境等上下文；
//! - 保留结尾：退出码、汇总、最后一条错误；
//! - 保留中间的错误行：报错往往不在首尾；
//! - 明确标注省略了多少字节，并给出 result handle，原文可逐字节回读。
//!
//! 该模块只生成“模型可见视图”，不修改、不哈希原文；哈希由结果库在
//! 入库时计算，压缩前后保持一致。

/// 默认内联上限：16 KiB。超过该值的工具结果转入结果库，只把压缩视图喂给模型。
pub const DEFAULT_INLINE_LIMIT_BYTES: usize = 16 * 1024;
/// 默认保留的开头行数。
pub const DEFAULT_HEAD_LINES: usize = 12;
/// 默认保留的结尾行数。
pub const DEFAULT_TAIL_LINES: usize = 8;
/// 单行最长字符数：防止一行超长 JSON 把预算吃光。
pub const DEFAULT_MAX_LINE_CHARS: usize = 240;
/// 中间错误行的保留上限：避免整屏都是 error 时把压缩视图撑爆。
pub const MAX_ERROR_LINES: usize = 24;

/// 省略提示里识别“错误行”的关键词（全部按小写比较）。
const ERROR_KEYWORDS: [&str; 10] =
    ["error", "panic", "failed", "denied", "cannot", "not found", "错误", "失败", "异常", "拒绝"];

/// 压缩视图配置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResultViewConfig {
    /// 内联上限（字节）；不超过该值时原样返回。
    pub inline_limit_bytes: usize,
    /// 开头保留行数。
    pub head_lines: usize,
    /// 结尾保留行数。
    pub tail_lines: usize,
    /// 单行最大字符数。
    pub max_line_chars: usize,
}

impl Default for ResultViewConfig {
    fn default() -> Self {
        Self {
            inline_limit_bytes: DEFAULT_INLINE_LIMIT_BYTES,
            head_lines: DEFAULT_HEAD_LINES,
            tail_lines: DEFAULT_TAIL_LINES,
            max_line_chars: DEFAULT_MAX_LINE_CHARS,
        }
    }
}

/// 一次压缩视图的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultView {
    /// 给模型看的文本（含省略提示）。
    pub text: String,
    /// 原文总字节数。
    pub total_bytes: usize,
    /// 视图中保留的原文字节数（不含省略提示）。
    pub kept_bytes: usize,
    /// 被省略的原文字节数。
    pub omitted_bytes: usize,
    /// 是否发生了压缩。
    pub truncated: bool,
}

/// 生成压缩视图。
///
/// `result_id` 是结果库里的句柄；未压缩时不会出现在文本里，避免污染短输出。
#[must_use]
pub fn render(text: &str, result_id: &str, config: ResultViewConfig) -> ResultView {
    let total_bytes = text.len();
    if total_bytes <= config.inline_limit_bytes {
        return ResultView {
            text: text.to_owned(),
            total_bytes,
            kept_bytes: total_bytes,
            omitted_bytes: 0,
            truncated: false,
        };
    }

    let lines: Vec<&str> = text.lines().collect();
    // 行数很少但单行很长时，按字节首尾截断，仍然给出结果句柄。
    if lines.len() <= config.head_lines.saturating_add(config.tail_lines) {
        return render_by_bytes(text, result_id, config, total_bytes);
    }

    let head_end = config.head_lines.min(lines.len());
    let tail_start = lines.len().saturating_sub(config.tail_lines).max(head_end);
    let mut selected: Vec<(usize, String)> = Vec::new();
    for (index, line) in lines.iter().take(head_end).enumerate() {
        selected.push((index, truncate_line(line, config.max_line_chars)));
    }

    // 中间的错误行：保序、去重、限量。
    let mut error_lines = 0usize;
    for (index, line) in lines.iter().enumerate().take(tail_start).skip(head_end) {
        if error_lines >= MAX_ERROR_LINES {
            break;
        }
        if is_error_line(line) {
            selected.push((index, truncate_line(line, config.max_line_chars)));
            error_lines += 1;
        }
    }

    for (offset, line) in lines.iter().skip(tail_start).enumerate() {
        selected.push((tail_start + offset, truncate_line(line, config.max_line_chars)));
    }
    selected.sort_by_key(|(index, _)| *index);
    selected.dedup_by_key(|(index, _)| *index);

    let kept_bytes: usize = selected.iter().map(|(_, line)| line.len()).sum::<usize>()
        + selected.len().saturating_sub(1);
    let mut omitted_bytes = total_bytes.saturating_sub(kept_bytes);
    let mut notice = omission_notice(omitted_bytes, result_id);
    // 加上提示后仍明显超出上限时，从尾部开始丢行（保留开头与错误行）。
    while kept_bytes.saturating_add(notice.len()) > config.inline_limit_bytes && selected.len() > 1
    {
        selected.pop();
        let kept: usize = selected.iter().map(|(_, line)| line.len()).sum::<usize>()
            + selected.len().saturating_sub(1);
        omitted_bytes = total_bytes.saturating_sub(kept);
        notice = omission_notice(omitted_bytes, result_id);
        if kept == 0 {
            break;
        }
    }

    let mut output = String::new();
    let mut previous: Option<usize> = None;
    for (index, line) in &selected {
        if let Some(last) = previous
            && index.saturating_sub(last) > 1
            && !output.ends_with(&notice)
        {
            // 中间被跳过的行用同一句省略提示占位，模型能看出断档位置。
            output.push_str(&notice);
            output.push('\n');
        }
        output.push_str(line);
        output.push('\n');
        previous = Some(*index);
    }
    if !output.ends_with(&notice) {
        output.push_str(&notice);
    }

    let kept_bytes: usize = selected.iter().map(|(_, line)| line.len()).sum::<usize>();
    ResultView {
        text: output,
        total_bytes,
        kept_bytes,
        omitted_bytes: total_bytes.saturating_sub(kept_bytes),
        truncated: true,
    }
}

/// 超长单行/超短行数场景：按字节首尾截断。
fn render_by_bytes(
    text: &str,
    result_id: &str,
    config: ResultViewConfig,
    total_bytes: usize,
) -> ResultView {
    let head_budget = config.inline_limit_bytes / 2;
    let tail_budget = config.inline_limit_bytes.saturating_sub(head_budget);
    let head = floor_char_boundary(text, head_budget);
    let tail_start = ceil_char_boundary(text, total_bytes.saturating_sub(tail_budget));
    let tail = text.get(tail_start..).unwrap_or_default();
    let kept_bytes = text.get(..head).map_or(0, str::len) + tail.len();
    let omitted_bytes = total_bytes.saturating_sub(kept_bytes);
    let notice = omission_notice(omitted_bytes, result_id);
    let output = format!("{}\n{}\n{}", &text[..head], notice, tail);
    ResultView { text: output, total_bytes, kept_bytes, omitted_bytes, truncated: true }
}

/// 生成省略提示；`result_id` 为空时退化为“不可回读”的明确警告。
fn omission_notice(omitted_bytes: usize, result_id: &str) -> String {
    if result_id.trim().is_empty() {
        return format!("…[省略 {omitted_bytes} 字节；本结果没有结果句柄，无法回读]…");
    }
    format!(
        "…[省略 {omitted_bytes} 字节；完整原文见 result_id={result_id}，可用 result_read 分页回读]…"
    )
}

/// 判断一行是否属于错误/拒绝类信息。
fn is_error_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    ERROR_KEYWORDS.iter().any(|keyword| lower.contains(keyword))
}

/// 按字符数截断单行。
fn truncate_line(line: &str, max_chars: usize) -> String {
    if line.chars().count() <= max_chars {
        return line.to_owned();
    }
    let mut output: String = line.chars().take(max_chars).collect();
    output.push('…');
    output
}

/// 找到不超过 `limit` 的最大字符边界。
fn floor_char_boundary(text: &str, limit: usize) -> usize {
    if limit >= text.len() {
        return text.len();
    }
    let mut index = limit;
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// 找到不小于 `limit` 的最小字符边界。
fn ceil_char_boundary(text: &str, limit: usize) -> usize {
    if limit >= text.len() {
        return text.len();
    }
    let mut index = limit;
    while index < text.len() && !text.is_char_boundary(index) {
        index += 1;
    }
    index
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_output_is_returned_unchanged() {
        let view = render("hello", "r1", ResultViewConfig::default());
        assert_eq!(view.text, "hello");
        assert!(!view.truncated);
        assert_eq!(view.omitted_bytes, 0);
    }

    #[test]
    fn long_output_keeps_head_tail_and_handle() {
        let text = (0..200).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
        let view = render(
            &text,
            "res-9",
            ResultViewConfig { inline_limit_bytes: 400, ..Default::default() },
        );
        assert!(view.truncated);
        assert!(view.text.contains("line 0"));
        assert!(view.text.contains("line 199"));
        assert!(view.text.contains("result_id=res-9"));
        assert!(view.omitted_bytes > 0);
    }

    #[test]
    fn error_line_in_the_middle_is_preserved() {
        let mut lines: Vec<String> = (0..100).map(|i| format!("line {i}")).collect();
        lines[50] = "Error: permission denied".to_owned();
        let text = lines.join("\n");
        let view = render(
            &text,
            "res-1",
            ResultViewConfig { inline_limit_bytes: 500, ..Default::default() },
        );
        assert!(view.text.contains("Error: permission denied"));
    }

    #[test]
    fn omission_notice_reports_missing_handle() {
        let text = "x".repeat(1000);
        let view =
            render(&text, "", ResultViewConfig { inline_limit_bytes: 100, ..Default::default() });
        assert!(view.truncated);
        assert!(view.text.contains("无法回读"));
    }

    #[test]
    fn byte_accounting_is_consistent() {
        let text = (0..50).map(|i| format!("第 {i} 行内容")).collect::<Vec<_>>().join("\n");
        let view =
            render(&text, "r2", ResultViewConfig { inline_limit_bytes: 300, ..Default::default() });
        assert_eq!(view.total_bytes, text.len());
        assert_eq!(view.omitted_bytes, text.len().saturating_sub(view.kept_bytes));
    }
}
