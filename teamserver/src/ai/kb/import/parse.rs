//! 文档解析：把 Markdown / HTML / 纯文本拆成「带标题面包屑的段落块」。
//!
//! 为什么不引第三方解析器：导入只要求三件事——标题层级、表格整片、可回链的
//! 行号。手写状态机足够，也符合仓库「不为索引功能新增依赖」的约束。HTML 先
//! 粗转换成 Markdown 形态（`<h2>` → `## 文本`、`<td>` → `|`），再走同一套块
//! 解析，避免两套逻辑各自漂移。
//!
//! 已知局限（按「宁可少报，不阻断开跑」处理）：
//! 1. 只认 ATX 标题（`#` 开头）与 HTML `h1`-`h6`，不认 Setext 下划线标题；
//! 2. HTML 实体只解码常见项与数字形式，未知实体原样保留；
//! 3. 表格要求每行以 `|` 起止；HTML 表格由转换器统一产出该形态。

use super::super::index::split_into_chunks;
use super::super::symbols::SymbolKind;
use super::{ImportFormat, KNOWLEDGE_CHUNK_KIND_DOC, KNOWLEDGE_CHUNK_KIND_TABLE};

/// 标题最大层级；Markdown ATX 与 HTML `h1`-`h6` 对齐。
const HEADING_MAX_LEVEL: usize = 6;
/// 单张表不超过该行数时整表成一片，避免表头与数据行被窗口切开。
const TABLE_MAX_LINES: usize = 120;
/// 超长表格切分时每片保留的数据行数；表头会另行重复。
const TABLE_SPLIT_ROWS: usize = 100;
/// 表格表头占用前几行：Markdown 是「标题行 + 分隔行」，HTML 没有分隔行。
const TABLE_HEADER_LINES_MARKDOWN: usize = 2;
const TABLE_HEADER_LINES_HTML: usize = 1;
/// HTML 实体名的最大字符数；超过视为普通文本，避免把长文本当实体。
const ENTITY_LOOKUP_MAX_CHARS: usize = 12;

/// 切片种类；落库为 `kb_chunk.kind`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SegmentKind {
    /// 普通正文切片。
    Doc,
    /// 表格切片：整表或按行切分后的表片。
    Table,
}

impl SegmentKind {
    /// 落库用的稳定标识。
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Doc => KNOWLEDGE_CHUNK_KIND_DOC,
            Self::Table => KNOWLEDGE_CHUNK_KIND_TABLE,
        }
    }
}

/// 一个可入库的切片：正文、行号、所属标题面包屑。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DocSegment {
    /// 切片种类。
    pub(crate) kind: SegmentKind,
    /// 标题面包屑（`文档标题 > 一级 > 二级`）；无标题时为文档标题。
    pub(crate) symbol: Option<String>,
    /// 起始行（1 起算，含）。
    pub(crate) start_line: usize,
    /// 结束行（1 起算，含）。
    pub(crate) end_line: usize,
    /// 切片正文。
    pub(crate) text: String,
}

/// 一个标题符号；供 `kb_symbol` 与「按标题定位」使用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DocSymbol {
    /// 标题文本（不含 `#`）。
    pub(crate) name: String,
    /// 符号种类，固定为 [`SymbolKind::Heading`]。
    pub(crate) kind: SymbolKind,
    /// 起始行（1 起算，含）。
    pub(crate) start_line: usize,
    /// 结束行（1 起算，含）；到下一个标题前一行为止。
    pub(crate) end_line: usize,
}

/// 一次解析的产物。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedDocument {
    /// 文档标题：HTML `<title>` 优先，其次首个一级标题，最后退回文件名。
    pub(crate) title: String,
    /// 切片清单，按原文顺序。
    pub(crate) segments: Vec<DocSegment>,
    /// 标题符号清单。
    pub(crate) symbols: Vec<DocSymbol>,
}

/// 一个标题在原文里的位置。
#[derive(Debug, Clone, PartialEq, Eq)]
struct HeadingMarker {
    /// 0 起的行下标。
    index: usize,
    /// 层级 1-6。
    level: usize,
    /// 标题文本。
    text: String,
}

/// 按格式解析文档；`fallback_title` 通常是文件名（不含扩展名）。
pub(crate) fn parse_document(
    text: &str,
    format: ImportFormat,
    fallback_title: &str,
) -> ParsedDocument {
    let normalized = normalize_newlines(text);
    let (body, html_title) = match format {
        ImportFormat::Html => html_to_markdown(&normalized),
        _ => (normalized, None),
    };
    let lines: Vec<&str> = body.lines().collect();
    let headings = if format == ImportFormat::Text { Vec::new() } else { collect_headings(&lines) };
    let title = pick_title(format, &headings, html_title.as_deref(), fallback_title);
    let total_lines = lines.len();

    let mut parsed = ParsedDocument { title, segments: Vec::new(), symbols: Vec::new() };
    // 标题区间：从本标题行到下一个标题的前一行；没有下一个标题则到文末。
    for (index, heading) in headings.iter().enumerate() {
        let next = headings.get(index + 1).map(|item| item.index).unwrap_or(total_lines);
        parsed.symbols.push(DocSymbol {
            name: heading.text.clone(),
            kind: SymbolKind::Heading,
            start_line: heading.index + 1,
            end_line: next.max(heading.index + 1),
        });
    }

    let html_mode = format == ImportFormat::Html;
    let header_rows = if html_mode { TABLE_HEADER_LINES_HTML } else { TABLE_HEADER_LINES_MARKDOWN };
    let mut stack: Vec<(usize, String)> = Vec::new();
    let mut line_index = 0usize;
    let mut heading_cursor = 0usize;
    let mut block_start = 0usize;
    let mut block_symbol: Option<String> = Some(parsed.title.clone());

    while line_index < total_lines {
        if let Some(heading) = headings.get(heading_cursor)
            && heading.index == line_index
        {
            flush_block(
                &lines,
                block_start,
                line_index,
                block_symbol.as_deref(),
                &mut parsed.segments,
            );
            // 同级标题替换上一节，低级标题保留父级，形成面包屑。
            while stack.last().map(|(level, _)| *level >= heading.level).unwrap_or(false) {
                stack.pop();
            }
            stack.push((heading.level, heading.text.clone()));
            block_symbol = Some(breadcrumb(&parsed.title, &stack));
            heading_cursor += 1;
            line_index += 1;
            block_start = line_index;
            continue;
        }
        if is_table_start(&lines, line_index, html_mode) {
            flush_block(
                &lines,
                block_start,
                line_index,
                block_symbol.as_deref(),
                &mut parsed.segments,
            );
            let mut end = line_index;
            while end < total_lines && is_pipe_row(lines[end]) {
                end += 1;
            }
            let symbol = breadcrumb(&parsed.title, &stack);
            push_table(
                &lines[line_index..end],
                line_index,
                &symbol,
                header_rows,
                &mut parsed.segments,
            );
            line_index = end;
            block_start = end;
            continue;
        }
        line_index += 1;
    }
    flush_block(&lines, block_start, total_lines, block_symbol.as_deref(), &mut parsed.segments);
    parsed
}

/// 把一段正文按 60 行窗口切分，行号换算回原文行。
fn flush_block(
    lines: &[&str],
    start: usize,
    end: usize,
    symbol: Option<&str>,
    out: &mut Vec<DocSegment>,
) {
    if end <= start {
        return;
    }
    let body_lines = &lines[start..end];
    if body_lines.iter().all(|line| line.trim().is_empty()) {
        return;
    }
    let body = body_lines.join("\n");
    for chunk in split_into_chunks(&body) {
        out.push(DocSegment {
            kind: SegmentKind::Doc,
            symbol: symbol.map(|text| text.to_string()),
            // 块起点是 0 起下标，chunk 行号是 1 起：两者相加正好是原文行号。
            start_line: start + chunk.start_line,
            end_line: start + chunk.end_line,
            text: chunk.text,
        });
    }
}

/// 表格成片：短表整片，长表按数据行切分并在每片重复表头。
fn push_table(
    rows: &[&str],
    offset: usize,
    symbol: &str,
    header_rows: usize,
    out: &mut Vec<DocSegment>,
) {
    if rows.is_empty() {
        return;
    }
    if rows.len() <= TABLE_MAX_LINES {
        out.push(DocSegment {
            kind: SegmentKind::Table,
            symbol: Some(symbol.to_string()),
            start_line: offset + 1,
            end_line: offset + rows.len(),
            text: rows.join("\n"),
        });
        return;
    }
    let header_len = header_rows.min(rows.len());
    let header = rows[..header_len].join("\n");
    let mut cursor = header_len;
    while cursor < rows.len() {
        let end = (cursor + TABLE_SPLIT_ROWS).min(rows.len());
        let mut text = header.clone();
        text.push('\n');
        text.push_str(&rows[cursor..end].join("\n"));
        out.push(DocSegment {
            kind: SegmentKind::Table,
            symbol: Some(symbol.to_string()),
            // 行号覆盖「表头 + 本片数据行」的连续区间，引用回链仍落在表内。
            start_line: offset + 1,
            end_line: offset + end,
            text,
        });
        cursor = end;
    }
}

/// 收集 Markdown 标题。
fn collect_headings(lines: &[&str]) -> Vec<HeadingMarker> {
    let mut headings = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if let Some((level, text)) = parse_heading(line) {
            headings.push(HeadingMarker { index, level, text });
        }
    }
    headings
}

/// 解析一行 ATX 标题：`### 标题`；`#标题` 与超过 6 级不算标题。
fn parse_heading(line: &str) -> Option<(usize, String)> {
    let trimmed = line.trim_start();
    let hashes = trimmed.chars().take_while(|ch| *ch == '#').count();
    if hashes == 0 || hashes > HEADING_MAX_LEVEL {
        return None;
    }
    let rest = &trimmed[hashes..];
    if !rest.starts_with(' ') {
        return None;
    }
    let text = rest.trim().trim_end_matches('#').trim();
    if text.is_empty() {
        return None;
    }
    Some((hashes, text.to_string()))
}

/// 标题面包屑：文档标题打头，逐级附上当前标题；相邻重复项只留一个。
fn breadcrumb(title: &str, stack: &[(usize, String)]) -> String {
    let mut parts: Vec<&str> = vec![title];
    for (_, text) in stack {
        if parts.last().copied() != Some(text.as_str()) {
            parts.push(text);
        }
    }
    parts.join(" > ")
}

/// 选文档标题：HTML `<title>` → 首个一级标题 → 首个任意标题 → 文件名。
fn pick_title(
    format: ImportFormat,
    headings: &[HeadingMarker],
    html_title: Option<&str>,
    fallback: &str,
) -> String {
    if let Some(title) = html_title {
        let trimmed = title.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    // PDF 的标题来自抽取器插入的「## 第 N 页」面包屑，用它当标题只会得到「第 1 页」；
    // 因此 PDF 一律用文件名兜底，页信息保留在切片符号里。
    if format == ImportFormat::Pdf {
        return fallback.to_string();
    }
    if format != ImportFormat::Text
        && let Some(first) =
            headings.iter().find(|item| item.level == 1).or_else(|| headings.first())
    {
        return first.text.clone();
    }
    fallback.to_string()
}

/// 统一换行：CRLF / CR 都变 LF，后续行号才和编辑器一致。
fn normalize_newlines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(ch);
        }
    }
    out
}

/// 判断该行是否可以作为表格开头。
fn is_table_start(lines: &[&str], index: usize, html_mode: bool) -> bool {
    let Some(current) = lines.get(index) else {
        return false;
    };
    if !is_pipe_row(current) {
        return false;
    }
    match lines.get(index + 1) {
        // Markdown 表格第二行必须是分隔行（`| --- | --- |`）。
        Some(next) if is_table_separator(next) => true,
        // HTML 转换没有分隔行，两个连续管道行即可视为表格。
        Some(next) if html_mode && is_pipe_row(next) => true,
        _ => false,
    }
}

/// 管道行：去掉首尾空白后以 `|` 起止，且至少有两个字符。
fn is_pipe_row(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.len() > 2 && trimmed.starts_with('|') && trimmed.ends_with('|')
}

/// 分隔行：只含 `|`、`-`、`:` 与空白，且至少一个 `-`。
fn is_table_separator(line: &str) -> bool {
    let trimmed = line.trim();
    if !trimmed.starts_with('|') {
        return false;
    }
    let mut saw_dash = false;
    for ch in trimmed.chars() {
        match ch {
            '|' | ':' | ' ' | '\t' => {}
            '-' => saw_dash = true,
            _ => return false,
        }
    }
    saw_dash
}

/// HTML 粗转换：结构标签变 Markdown 形态，脚本/样式整段丢弃。
///
/// 返回转换后的文本和 `<title>` 文本（没有则为 `None`）。
fn html_to_markdown(html: &str) -> (String, Option<String>) {
    let mut out = String::with_capacity(html.len());
    let mut title: Option<String> = None;
    let mut title_buffer = String::new();
    let mut in_title = false;
    let mut skip_tag: Option<String> = None;
    // 是否处于 <table> 内部：表格内的源码换行由 </tr> 统一产出。
    let mut in_table = false;
    let mut cursor = 0usize;

    while cursor < html.len() {
        let rest = &html[cursor..];
        let Some(ch) = rest.chars().next() else {
            break;
        };
        if ch == '<' {
            if rest.starts_with("<!--") {
                match rest.find("-->") {
                    Some(end) => cursor += end + "-->".len(),
                    None => break,
                }
                continue;
            }
            let Some(relative_close) = rest.find('>') else {
                break;
            };
            let inner = rest[1..relative_close].trim();
            let closing = inner.starts_with('/');
            let name: String = inner
                .trim_start_matches('/')
                .chars()
                .take_while(|item| item.is_ascii_alphanumeric())
                .collect::<String>()
                .to_ascii_lowercase();
            let advance = cursor + relative_close + 1;

            if let Some(active) = skip_tag.clone() {
                if closing && name == active {
                    skip_tag = None;
                }
                cursor = advance;
                continue;
            }
            if !closing && (name == "script" || name == "style") {
                skip_tag = Some(name);
                cursor = advance;
                continue;
            }
            if name == "title" {
                if closing {
                    in_title = false;
                    let text = collapse_whitespace(&title_buffer);
                    if !text.is_empty() {
                        title = Some(text);
                    }
                } else {
                    in_title = true;
                }
                cursor = advance;
                continue;
            }
            if let Some(level) = heading_level(&name) {
                if closing {
                    out.push('\n');
                } else {
                    push_newline(&mut out);
                    out.push_str(&"#".repeat(level));
                    out.push(' ');
                }
                cursor = advance;
                continue;
            }
            match name.as_str() {
                // 表格统一产出 `| 单元格 | 单元格 |` 行，交给 Markdown 表格检测。
                "tr" if closing => out.push_str("|\n"),
                "td" | "th" => {
                    if closing {
                        out.push(' ');
                    } else {
                        out.push_str("| ");
                    }
                }
                "table" => {
                    // 打开/关闭表格时清空表格状态；行边界由 `</tr>` 负责。
                    in_table = !closing;
                    push_newline(&mut out);
                }
                "br" => push_newline(&mut out),
                "li" if !closing => {
                    push_newline(&mut out);
                    out.push_str("- ");
                }
                "p" | "div" | "section" | "article" | "header" | "footer" | "blockquote"
                | "pre" | "ul" | "ol" | "main" | "nav" | "form" => push_newline(&mut out),
                _ => {}
            }
            cursor = advance;
            continue;
        }

        // 表格内的源码换行与缩进全部吞掉：`</tr>` 已经产出真正的行边界，
        // 保留源码换行会让相邻管道行之间多出空行，直接破坏表格识别。
        if in_table && (ch == '\n' || ch == '\r' || ch == '\t' || ch == ' ') {
            let keep_space =
                (ch == ' ' || ch == '\t') && !out.ends_with(' ') && !out.ends_with('\n');
            if keep_space {
                out.push(' ');
            }
            cursor += ch.len_utf8();
            continue;
        }
        if ch == '&'
            && let Some(semicolon) = rest.find(';')
            && semicolon <= ENTITY_LOOKUP_MAX_CHARS
            && let Some(decoded) = decode_entity(&rest[1..semicolon])
        {
            if in_title {
                title_buffer.push(decoded);
            } else {
                out.push(decoded);
            }
            cursor += semicolon + 1;
            continue;
        }
        if in_title {
            title_buffer.push(ch);
        } else {
            out.push(ch);
        }
        cursor += ch.len_utf8();
    }

    (collapse_blank_lines(&out), title)
}

/// 标签名是否为 `h1`-`h6`，返回层级。
fn heading_level(name: &str) -> Option<usize> {
    let bytes = name.as_bytes();
    if bytes.len() == 2 && bytes[0] == b'h' && (b'1'..=b'6').contains(&bytes[1]) {
        Some((bytes[1] - b'0') as usize)
    } else {
        None
    }
}

/// 连续换行合并成一个，避免标签堆叠产生大段空白。
fn push_newline(out: &mut String) {
    if !out.ends_with('\n') {
        out.push('\n');
    }
}

/// 空白折叠：标题与单行摘要用。
fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 空行折叠：连续空行只留一行；行尾空白去掉。
fn collapse_blank_lines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut blank_run = 0usize;
    for line in text.lines() {
        let trimmed = line.trim_end();
        if trimmed.trim().is_empty() {
            blank_run += 1;
            if blank_run > 1 {
                continue;
            }
        } else {
            blank_run = 0;
        }
        out.push_str(trimmed);
        out.push('\n');
    }
    while out.ends_with("\n\n") {
        out.pop();
    }
    out
}

/// 常见的 HTML 实体；数字形式（`&#39;` / `&#x27;`）一并支持。
fn decode_entity(entity: &str) -> Option<char> {
    match entity {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some(' '),
        "mdash" => Some('—'),
        "ndash" => Some('–'),
        _ => {
            let number = entity.strip_prefix('#')?;
            let code =
                if let Some(hex) = number.strip_prefix('x').or_else(|| number.strip_prefix('X')) {
                    u32::from_str_radix(hex, 16).ok()?
                } else {
                    number.parse::<u32>().ok()?
                };
            char::from_u32(code)
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    /// HTML 表格必须整表成片：源码换行与缩进不得插入相邻管道行之间。
    #[test]
    fn html_table_becomes_single_table_segment() {
        let html = "<html><head><title>指南</title></head><body>\
                    <h2>参数表</h2>\
                    <table>\n  <tr><th>参数</th><th>取值</th></tr>\n  <tr><td>模式</td><td>值</td></tr>\n</table>\
                    </body></html>";
        let parsed = parse_document(html, ImportFormat::Html, "guide");
        let tables: Vec<&DocSegment> =
            parsed.segments.iter().filter(|item| item.kind == SegmentKind::Table).collect();
        assert_eq!(tables.len(), 1, "HTML 表格应只产出一片");
        assert_eq!(tables[0].text, "| 参数 | 取值 |\n| 模式 | 值 |");
    }

    /// 缺少分隔行的 Markdown 管道文本不能被误判成表格。
    #[test]
    fn markdown_pipe_text_without_separator_is_not_table() {
        let markdown = "# 标题\n\n| 甲 | 乙 |\n\n| 丙 | 丁 |\n";
        let parsed = parse_document(markdown, ImportFormat::Markdown, "note");
        assert!(parsed.segments.iter().all(|item| item.kind == SegmentKind::Doc));
    }
}
