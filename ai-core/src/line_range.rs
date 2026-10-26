//! 按行区间从文件内容里取片段：让只读文件工具“只看关心的几十行”。
//!
//! 借鉴 claw-code 的 `rust/crates/runtime/src/line_range_selector.rs`
//! （`parse_selector`、`parse_single_range`、`merge_ranges`）：
//! <https://github.com/ultraworkers/claw-code>，MIT 许可，参考提交 `8aab1d4`。
//!
//! 与上游的差异（都是刻意的）：
//! - 上游的 `:conflicts` 绑定 git；这里只按冲突标记截取，不调用 git，
//!   因此远程 agent 上的任意文本文件都能用；
//! - 上游没有长度与区间数量上限。这里加了 [`MAX_SELECTOR_CHARS`] 与
//!   [`MAX_RANGES`]，避免一个超长选择器把匹配变成 CPU 消耗战；
//! - 上游只负责解析，取文本由调用方自己写。本仓库需要“一次调用拿到选中内容
//!   + 是否被截断”，所以把应用逻辑 [`apply`] 也放在同一模块。

use std::num::ParseIntError;

use thiserror::Error;

/// 单次默认最多返回的行数：防止 `:raw` 把整个大文件灌进上下文。
pub const DEFAULT_MAX_LINES: usize = 2_000;
/// 选择器字符串最大长度（按字符计，不是字节）。
pub const MAX_SELECTOR_CHARS: usize = 512;
/// 一个选择器里最多允许的区间数（合并前）。
pub const MAX_RANGES: usize = 64;

/// 合并冲突的开始标记。
const CONFLICT_START: &str = "<<<<<<<";
/// 合并冲突的结束标记。
const CONFLICT_END: &str = ">>>>>>>";

/// 一条行区间：1 起算、两端闭区间。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineRange {
    /// 起始行号（1 起算，含）。
    pub start_line: usize,
    /// 结束行号（1 起算，含）。
    pub end_line: usize,
}

impl LineRange {
    /// 构造一条行区间。
    #[must_use]
    pub const fn new(start_line: usize, end_line: usize) -> Self {
        Self { start_line, end_line }
    }

    /// 区间内的行数；区间非法（起点晚于终点）时返回 0。
    #[must_use]
    pub fn len(&self) -> usize {
        if self.is_valid() { self.end_line - self.start_line + 1 } else { 0 }
    }

    /// 区间是否为空（非法区间也视为空）。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 区间是否合法：两端都 ≥ 1，且起点不晚于终点。
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.start_line > 0 && self.end_line >= self.start_line
    }

    /// 转成 0 起算的 `(start, end)`，供切片使用。
    ///
    /// 非法区间会退化成 `(0, 0)`；调用方应先用 [`LineRange::is_valid`] 判断。
    #[must_use]
    pub fn zero_indexed(&self) -> (usize, usize) {
        if self.is_valid() { (self.start_line - 1, self.end_line - 1) } else { (0, 0) }
    }
}

/// 解析后的行选择器。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineSelector {
    /// 没写选择器：整份文件（受行数上限约束）。
    None,
    /// `raw`：原样返回整份文件（仍受行数上限约束，超出标记截断）。
    Raw,
    /// `conflicts`：只取合并冲突块（含标记行）。
    Conflicts,
    /// 具体行区间，已排序并合并重叠/相邻区间。
    Lines(Vec<LineRange>),
}

/// 行选择器的解析错误。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum LineRangeError {
    /// 选择器字符串超过长度上限。
    #[error("选择器过长：{chars} 字符，上限 {max}")]
    TooLong {
        /// 实际字符数。
        chars: usize,
        /// 允许的最大字符数。
        max: usize,
    },
    /// 区间数量超过上限。
    #[error("区间数量过多：{count} 个，上限 {max}")]
    TooManyRanges {
        /// 实际解析出的区间数。
        count: usize,
        /// 允许的最大区间数。
        max: usize,
    },
    /// 语法本身不成立（如 `5-`、`+10`、空段）。
    #[error("格式错误：`{0}`")]
    InvalidFormat(String),
    /// 数字解析失败。
    #[error("数字解析失败：`{raw}`（{source}）")]
    InvalidNumber {
        /// 解析失败的原始片段。
        raw: String,
        /// 标准库给出的原因。
        #[source]
        source: ParseIntError,
    },
    /// 数字合法但语义不成立（0 行、起点晚于终点、计数溢出）。
    #[error("区间无效：{0}")]
    InvalidRange(String),
}

/// 解析选择器字符串。
///
/// 支持（前导 `:` 可有可无）：
/// - `""` → [`LineSelector::None`]
/// - `raw` → [`LineSelector::Raw`]
/// - `conflicts` → [`LineSelector::Conflicts`]
/// - `50` → 第 50 行
/// - `50-200` → 第 50 到 200 行（闭区间）
/// - `50+150` → 从第 50 行起 150 行（即 50-199）
/// - `5-16,960-973` → 多段，重叠/相邻会自动合并
pub fn parse_selector(selector: &str) -> Result<LineSelector, LineRangeError> {
    let trimmed = selector.trim();
    // 允许从工具参数里直接带 `:`（如 `:50-200`），避免调用方各自剥前缀。
    let trimmed = trimmed.strip_prefix(':').unwrap_or(trimmed).trim();

    if trimmed.is_empty() {
        return Ok(LineSelector::None);
    }

    let char_count = trimmed.chars().count();
    if char_count > MAX_SELECTOR_CHARS {
        return Err(LineRangeError::TooLong { chars: char_count, max: MAX_SELECTOR_CHARS });
    }

    match trimmed {
        "raw" => Ok(LineSelector::Raw),
        "conflicts" => Ok(LineSelector::Conflicts),
        _ => parse_line_ranges(trimmed),
    }
}

/// 解析逗号分隔的行区间列表。
fn parse_line_ranges(selector: &str) -> Result<LineSelector, LineRangeError> {
    let mut ranges = Vec::new();
    for part in selector.split(',') {
        let part = part.trim();
        // 允许结尾多一个逗号（`5-16,`），不把它当错误。
        if part.is_empty() {
            continue;
        }
        ranges.push(parse_single_range(part)?);
        if ranges.len() > MAX_RANGES {
            return Err(LineRangeError::TooManyRanges { count: ranges.len(), max: MAX_RANGES });
        }
    }

    if ranges.is_empty() {
        Ok(LineSelector::None)
    } else {
        Ok(LineSelector::Lines(merge_ranges(ranges)))
    }
}

/// 解析单段：`50`、`50-200`、`50+150`。
///
/// 先判断 `+` 再判断 `-`，因为 `50+150` 里没有 `-`，而 `-5` 这类前导负号
/// 会落到数字解析失败，报错信息比“格式错误”更具体。
pub fn parse_single_range(text: &str) -> Result<LineRange, LineRangeError> {
    if let Some((start_raw, count_raw)) = text.split_once('+') {
        let start = parse_line_number(start_raw, text)?;
        let count = parse_line_number(count_raw, text)?;
        // 起点 + 计数 - 1；溢出说明选择器荒唐，直接拒绝而不是回绕。
        let end = start
            .checked_add(count - 1)
            .ok_or_else(|| LineRangeError::InvalidRange(format!("区间溢出：`{text}`")))?;
        return Ok(LineRange::new(start, end));
    }

    if let Some((start_raw, end_raw)) = text.split_once('-') {
        let start = parse_line_number(start_raw, text)?;
        let end = parse_line_number(end_raw, text)?;
        if start > end {
            return Err(LineRangeError::InvalidRange(format!(
                "起始行 {start} 大于结束行 {end}（`{text}`）"
            )));
        }
        return Ok(LineRange::new(start, end));
    }

    let line = parse_line_number(text, text)?;
    Ok(LineRange::new(line, line))
}

/// 解析一个正整数行号/行数。
fn parse_line_number(raw: &str, whole: &str) -> Result<usize, LineRangeError> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(LineRangeError::InvalidFormat(whole.to_string()));
    }
    let value: usize = raw
        .parse()
        .map_err(|source| LineRangeError::InvalidNumber { raw: raw.to_string(), source })?;
    if value == 0 {
        return Err(LineRangeError::InvalidRange(format!("行号与行数必须 >= 1（`{whole}`）")));
    }
    Ok(value)
}

/// 排序并合并重叠/相邻的区间。
fn merge_ranges(mut ranges: Vec<LineRange>) -> Vec<LineRange> {
    ranges.sort_by_key(|range| range.start_line);
    let mut merged: Vec<LineRange> = Vec::with_capacity(ranges.len());
    for range in ranges {
        match merged.last_mut() {
            // `saturating_add` 防止 `end_line = usize::MAX` 时回绕成 0。
            Some(last) if range.start_line <= last.end_line.saturating_add(1) => {
                last.end_line = last.end_line.max(range.end_line);
            }
            _ => merged.push(range),
        }
    }
    merged
}

/// 选取结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectedText {
    /// 选中的正文（`\n` 连接，不含行号）。
    pub text: String,
    /// 选择器命中的行数（截断前）。
    pub matched_lines: usize,
    /// 实际写进 [`SelectedText::text`] 的行数。
    pub returned_lines: usize,
    /// 文件总行数（按 `str::lines` 计，结尾换行不算一行）。
    pub total_lines: usize,
    /// 是否因为行数上限被截断。
    pub truncated: bool,
    /// 实际返回的连续区间（1 起算，已按文件长度裁剪）。
    pub ranges: Vec<LineRange>,
}

/// 按选择器从文件内容里取文本。
///
/// `max_lines` 传 0 表示用 [`DEFAULT_MAX_LINES`]。超出上限时从后往前截断，
/// 并把 [`SelectedText::truncated`] 置为 true；调用方应把这个标记展示给模型，
/// 否则模型会以为“文件就这么长”。
#[must_use]
pub fn apply(content: &str, selector: &LineSelector, max_lines: usize) -> SelectedText {
    let limit = if max_lines == 0 { DEFAULT_MAX_LINES } else { max_lines };
    let lines: Vec<&str> = content.lines().collect();
    let total_lines = lines.len();

    let mut indices: Vec<usize> = match selector {
        // 没写选择器与 `raw` 都取整份文件；差别只在调用方展示时是否加行号。
        LineSelector::None | LineSelector::Raw => (0..total_lines).collect(),
        LineSelector::Conflicts => conflict_line_indices(&lines),
        LineSelector::Lines(ranges) => {
            let mut indices = Vec::new();
            for range in ranges {
                if !range.is_valid() || range.start_line > total_lines {
                    continue;
                }
                let start = range.start_line - 1;
                // 超过文件末尾的区间裁剪到最后一行，而不是报错：
                // 模型常见的 `50+150` 往往会越过文件尾。
                let end = range.end_line.min(total_lines) - 1;
                indices.extend(start..=end);
            }
            indices
        }
    };

    // 手工构造的 `Lines` 可能重叠/乱序；统一排序去重，保证输出稳定。
    indices.sort_unstable();
    indices.dedup();

    let matched_lines = indices.len();
    let truncated = matched_lines > limit;
    if truncated {
        indices.truncate(limit);
    }

    let text = indices.iter().map(|index| lines[*index]).collect::<Vec<&str>>().join("\n");

    SelectedText {
        text,
        matched_lines,
        returned_lines: indices.len(),
        total_lines,
        truncated,
        ranges: indices_to_ranges(&indices),
    }
}

/// 找出合并冲突块所占的行号（含 `<<<<<<<` / `=======` / `>>>>>>>` 标记）。
///
/// 未闭合的冲突会一直取到文件末尾：这比“静默丢掉后半段”更安全，
/// 人一眼能看出文件本身坏了。
fn conflict_line_indices(lines: &[&str]) -> Vec<usize> {
    let mut indices = Vec::new();
    let mut inside = false;
    for (index, line) in lines.iter().enumerate() {
        if line.starts_with(CONFLICT_START) {
            inside = true;
        }
        if inside {
            indices.push(index);
        }
        if line.starts_with(CONFLICT_END) {
            inside = false;
        }
    }
    indices
}

/// 把升序行号压缩成连续区间。
fn indices_to_ranges(indices: &[usize]) -> Vec<LineRange> {
    let mut ranges: Vec<LineRange> = Vec::new();
    for index in indices {
        let line = index + 1;
        match ranges.last_mut() {
            Some(last) if last.end_line.saturating_add(1) == line => {
                last.end_line = line;
            }
            _ => ranges.push(LineRange::new(line, line)),
        }
    }
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_selector_means_no_selector() {
        assert_eq!(parse_selector("").expect("空选择器"), LineSelector::None);
        assert_eq!(parse_selector("   ").expect("空白"), LineSelector::None);
        assert_eq!(parse_selector(":").expect("只有冒号"), LineSelector::None);
    }

    #[test]
    fn leading_colon_is_tolerated() {
        let parsed = parse_selector(":50-60").expect("带冒号");
        assert_eq!(parsed, LineSelector::Lines(vec![LineRange::new(50, 60)]));
    }

    #[test]
    fn raw_and_conflicts_keywords_are_case_sensitive() {
        assert_eq!(parse_selector("raw").expect("raw"), LineSelector::Raw);
        assert_eq!(parse_selector("conflicts").expect("conflicts"), LineSelector::Conflicts);
        // 大写不是关键字，会被当成行区间解析并报错。
        assert!(parse_selector("RAW").is_err());
    }

    #[test]
    fn single_line_selector() {
        assert_eq!(
            parse_selector("50").expect("单行"),
            LineSelector::Lines(vec![LineRange::new(50, 50)])
        );
    }

    #[test]
    fn start_end_selector() {
        assert_eq!(
            parse_selector("50-200").expect("区间"),
            LineSelector::Lines(vec![LineRange::new(50, 200)])
        );
    }

    #[test]
    fn start_plus_count_selector() {
        // 50 起 150 行 = 50..=199。
        assert_eq!(
            parse_selector("50+150").expect("起点加计数"),
            LineSelector::Lines(vec![LineRange::new(50, 199)])
        );
        assert_eq!(
            parse_selector("50+1").expect("一行"),
            LineSelector::Lines(vec![LineRange::new(50, 50)])
        );
    }

    #[test]
    fn multiple_ranges_are_kept_in_order() {
        assert_eq!(
            parse_selector("960-973,5-16").expect("多段"),
            LineSelector::Lines(vec![LineRange::new(5, 16), LineRange::new(960, 973),])
        );
    }

    #[test]
    fn overlapping_ranges_are_merged() {
        assert_eq!(
            parse_selector("5-16,10-20").expect("重叠"),
            LineSelector::Lines(vec![LineRange::new(5, 20)])
        );
    }

    #[test]
    fn adjacent_ranges_are_merged() {
        assert_eq!(
            parse_selector("5-16,17-20").expect("相邻"),
            LineSelector::Lines(vec![LineRange::new(5, 20)])
        );
    }

    #[test]
    fn start_after_end_is_rejected() {
        let error = parse_selector("200-50").expect_err("起点晚于终点");
        assert!(matches!(error, LineRangeError::InvalidRange(_)));
    }

    #[test]
    fn zero_line_is_rejected() {
        for input in ["0", "0-10", "10-0", "10+0"] {
            let error = parse_selector(input).expect_err("0 行非法");
            assert!(matches!(error, LineRangeError::InvalidRange(_)), "{input} 应报区间无效");
        }
    }

    #[test]
    fn malformed_fragments_are_rejected() {
        for input in ["5-", "-5", "5+", "+10", "abc", "5-abc"] {
            assert!(parse_selector(input).is_err(), "{input} 应解析失败");
        }
    }

    #[test]
    fn trailing_comma_is_tolerated() {
        assert_eq!(
            parse_selector("5-16,").expect("结尾逗号"),
            LineSelector::Lines(vec![LineRange::new(5, 16)])
        );
    }

    #[test]
    fn overlong_selector_is_rejected() {
        let input = "1".repeat(MAX_SELECTOR_CHARS + 1);
        let error = parse_selector(&input).expect_err("过长");
        assert!(matches!(error, LineRangeError::TooLong { .. }));
    }

    #[test]
    fn too_many_ranges_are_rejected() {
        let input =
            (1..=MAX_RANGES + 1).map(|line| line.to_string()).collect::<Vec<String>>().join(",");
        let error = parse_selector(&input).expect_err("区间过多");
        assert!(matches!(error, LineRangeError::TooManyRanges { .. }));
    }

    #[test]
    fn count_overflow_is_rejected() {
        let input = format!("2+{}", usize::MAX);
        let error = parse_selector(&input).expect_err("溢出");
        assert!(matches!(error, LineRangeError::InvalidRange(_)));
    }

    #[test]
    fn line_range_helpers_are_consistent() {
        let range = LineRange::new(3, 5);
        assert!(range.is_valid());
        assert!(!range.is_empty());
        assert_eq!(range.len(), 3);
        assert_eq!(range.zero_indexed(), (2, 4));

        let invalid = LineRange::new(5, 3);
        assert!(!invalid.is_valid());
        assert!(invalid.is_empty());
        assert_eq!(invalid.len(), 0);
        assert_eq!(invalid.zero_indexed(), (0, 0));
    }

    #[test]
    fn apply_none_returns_whole_file() {
        let content = "a\nb\nc\n";
        let selected = apply(content, &LineSelector::None, 0);
        assert_eq!(selected.text, "a\nb\nc");
        assert_eq!(selected.total_lines, 3);
        assert_eq!(selected.returned_lines, 3);
        assert!(!selected.truncated);
        assert_eq!(selected.ranges, vec![LineRange::new(1, 3)]);
    }

    #[test]
    fn apply_raw_keeps_crlf_free_line_joining() {
        // `str::lines` 会去掉 `\r`，输出统一成 LF，便于模型阅读。
        let content = "a\r\nb\r\n";
        let selected = apply(content, &LineSelector::Raw, 0);
        assert_eq!(selected.text, "a\nb");
    }

    #[test]
    fn apply_single_range_returns_only_that_range() {
        let content = "1\n2\n3\n4\n5";
        let selector = LineSelector::Lines(vec![LineRange::new(2, 4)]);
        let selected = apply(content, &selector, 0);
        assert_eq!(selected.text, "2\n3\n4");
        assert_eq!(selected.matched_lines, 3);
        assert_eq!(selected.ranges, vec![LineRange::new(2, 4)]);
    }

    #[test]
    fn apply_clamps_ranges_past_end_of_file() {
        let content = "1\n2\n3";
        let selector = LineSelector::Lines(vec![LineRange::new(3, 100)]);
        let selected = apply(content, &selector, 0);
        assert_eq!(selected.text, "3");
        assert_eq!(selected.matched_lines, 1);
        assert_eq!(selected.total_lines, 3);
    }

    #[test]
    fn apply_returns_empty_when_range_starts_past_end() {
        let content = "1\n2\n3";
        let selector = LineSelector::Lines(vec![LineRange::new(50, 60)]);
        let selected = apply(content, &selector, 0);
        assert_eq!(selected.text, "");
        assert_eq!(selected.matched_lines, 0);
        assert!(!selected.truncated);
    }

    #[test]
    fn apply_truncates_at_limit_and_flags_it() {
        let content = (1..=10).map(|line| line.to_string()).collect::<Vec<String>>().join("\n");
        let selected = apply(&content, &LineSelector::None, 4);
        assert_eq!(selected.text, "1\n2\n3\n4");
        assert_eq!(selected.matched_lines, 10);
        assert_eq!(selected.returned_lines, 4);
        assert!(selected.truncated);
    }

    #[test]
    fn apply_multiple_ranges_joins_in_file_order() {
        let content = "1\n2\n3\n4\n5\n6";
        let selector = LineSelector::Lines(vec![LineRange::new(1, 1), LineRange::new(5, 6)]);
        let selected = apply(content, &selector, 0);
        assert_eq!(selected.text, "1\n5\n6");
        assert_eq!(selected.ranges, vec![LineRange::new(1, 1), LineRange::new(5, 6)]);
    }

    #[test]
    fn apply_dedupes_overlapping_manual_ranges() {
        let content = "1\n2\n3\n4";
        let selector = LineSelector::Lines(vec![LineRange::new(1, 3), LineRange::new(2, 4)]);
        let selected = apply(content, &selector, 0);
        assert_eq!(selected.text, "1\n2\n3\n4");
        assert_eq!(selected.returned_lines, 4);
    }

    #[test]
    fn apply_conflicts_keeps_marker_blocks_only() {
        let content = "\
before\n\
<<<<<<< HEAD\n\
ours\n\
=======\n\
theirs\n\
>>>>>>> feature\n\
after";
        let selected = apply(content, &LineSelector::Conflicts, 0);
        assert_eq!(selected.text, "<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> feature");
        assert_eq!(selected.matched_lines, 5);
    }

    #[test]
    fn apply_conflicts_without_markers_returns_nothing() {
        let selected = apply("plain\ntext\n", &LineSelector::Conflicts, 0);
        assert_eq!(selected.text, "");
        assert_eq!(selected.matched_lines, 0);
    }

    #[test]
    fn apply_conflicts_dangling_block_runs_to_end_of_file() {
        let content = "<<<<<<< HEAD\nours\n=======\ntheirs";
        let selected = apply(content, &LineSelector::Conflicts, 0);
        assert_eq!(selected.text, "<<<<<<< HEAD\nours\n=======\ntheirs");
    }
}
