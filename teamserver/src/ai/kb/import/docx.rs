//! DOCX 抽取：把 ZIP 里的 `word/document.xml` 还原成 Markdown 形态文本。
//!
//! 为什么手写而不是引 XML 库：只需要 `w:p`（段落）、`w:pStyle`（标题层级）、
//! `w:t`（文本）、`w:tab` / `w:br`（制表与换行）、`w:tbl`（表格）五类节点，
//! 线性扫描足够，也符合「导入功能不新增依赖」的约束。
//!
//! 输出约定：
//! 1. `Heading1`..`Heading6` → `#` 到 `######`；`Title` → `#`；`Subtitle` → `##`；
//! 2. 每个 `w:p` 输出一行，段内 `w:br` 继续拆行；
//! 3. 表格输出标准 Markdown 管道表（首行当表头），交给 `parse.rs` 整片入库；
//! 4. `mc:Fallback` 分支整段跳过，否则同一段文字会因兼容分支出现两次。
//!
//! 已知局限：不解析页眉页脚、脚注、批注，也不处理 `w:sdt` 内容控件的重复副本。

use super::KNOWLEDGE_IMPORT_MAX_FILE_BYTES;
use super::zip_reader::{ZipError, find_entry, read_entries, read_entry_data};

/// 正文 XML 在 ZIP 包内的固定路径。
const DOCUMENT_XML_PATH: &str = "word/document.xml";
/// Word 标题样式的名字前缀（英文版与部分本地化版本都用它）。
const HEADING_STYLE_PREFIX: &str = "heading";
/// `Title` 样式按一级标题处理。
const TITLE_STYLE: &str = "title";
/// `Subtitle` 样式按二级标题处理。
const SUBTITLE_STYLE: &str = "subtitle";
/// 标题最大层级，与 Markdown ATX 的 `######` 对齐。
const HEADING_MAX_LEVEL: usize = 6;
/// 管道表单元格里需要转义的字符。
const TABLE_CELL_ESCAPE: char = '|';
/// 结构体默认值里「不属于任何标题」的层级标记。
const NO_HEADING: usize = 0;

/// DOCX 抽取失败原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DocxError {
    /// ZIP 层解析失败（不是 ZIP、条目损坏、解压失败）。
    Zip(ZipError),
    /// ZIP 里找不到 `word/document.xml`，通常不是 DOCX。
    MissingBody,
    /// 正文 XML 解析后没有任何可见文本（空白文档或纯图片文档）。
    NoContent,
}

impl std::fmt::Display for DocxError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Zip(error) => write!(formatter, "DOCX 容器解析失败: {error}"),
            Self::MissingBody => write!(formatter, "DOCX 缺少 word/document.xml"),
            Self::NoContent => write!(formatter, "DOCX 正文没有可导入的文本"),
        }
    }
}

impl From<ZipError> for DocxError {
    fn from(error: ZipError) -> Self {
        Self::Zip(error)
    }
}

/// 抽取 DOCX 正文，返回 Markdown 形态文本。
pub(crate) fn extract_markdown(bytes: &[u8]) -> Result<String, DocxError> {
    let entries = read_entries(bytes)?;
    let entry = find_entry(&entries, DOCUMENT_XML_PATH).ok_or(DocxError::MissingBody)?;
    // 条目自身的解压输出同样走 32 MB 上限，挡住「小包解出巨文件」的膨胀包。
    let data = read_entry_data(bytes, entry, KNOWLEDGE_IMPORT_MAX_FILE_BYTES as usize)?;
    let xml = String::from_utf8_lossy(&data);
    let markdown = render_document(&xml);
    if markdown.trim().is_empty() {
        return Err(DocxError::NoContent);
    }
    Ok(markdown)
}

/// 把 `word/document.xml` 扫成 Markdown 文本。
fn render_document(xml: &str) -> String {
    let mut renderer = Renderer::new();
    let mut offset = 0usize;
    while let Some(relative) = xml[offset..].find('<') {
        let tag_start = offset + relative;
        let Some(tag_length) = xml[tag_start..].find('>') else {
            // 尾部残缺标签：剩余内容无法再解析，直接结束。
            break;
        };
        let tag_end = tag_start + tag_length;
        let raw = &xml[tag_start + 1..tag_end];
        offset = tag_end + 1;
        // XML 声明、注释、DOCTYPE 都不参与正文。
        if raw.starts_with('!') || raw.starts_with('?') {
            continue;
        }
        let closing = raw.starts_with('/');
        let body = raw.trim_start_matches('/');
        let self_closing = body.ends_with('/');
        let body = body.trim_end_matches('/');
        let name = body.split_whitespace().next().unwrap_or("");
        match name {
            "w:t" if !closing && !self_closing => {
                let content_start = offset;
                let Some(content_length) = xml[content_start..].find("</w:t>") else {
                    offset = xml.len();
                    continue;
                };
                let content_end = content_start + content_length;
                if renderer.is_visible() {
                    renderer.paragraph.push_str(&decode_entities(&xml[content_start..content_end]));
                }
                offset = content_end + "</w:t>".len();
            }
            "w:pStyle" if !closing => {
                if let Some(value) = attribute_value(body, "w:val") {
                    renderer.heading_level = heading_level_for_style(value).unwrap_or(NO_HEADING);
                }
            }
            "w:p" => {
                if closing {
                    renderer.flush_paragraph();
                } else {
                    renderer.begin_paragraph();
                }
            }
            "w:tab" if !closing => renderer.paragraph.push('\t'),
            "w:br" | "w:cr" if !closing => renderer.paragraph.push('\n'),
            "w:tbl" => {
                if closing {
                    renderer.flush_table();
                } else {
                    renderer.begin_table();
                }
            }
            "w:tr" => {
                if closing {
                    renderer.flush_row();
                } else {
                    renderer.begin_row();
                }
            }
            "w:tc" => {
                if closing {
                    renderer.flush_cell();
                } else {
                    renderer.begin_cell();
                }
            }
            "mc:Fallback" => {
                // 兼容分支里是同一段内容的副本，跳过整段避免重复入库。
                if closing {
                    renderer.fallback_depth = renderer.fallback_depth.saturating_sub(1);
                } else if !self_closing {
                    renderer.fallback_depth += 1;
                }
            }
            _ => {}
        }
    }
    renderer.flush_paragraph();
    renderer.finish()
}

/// 线性扫描期间的全部状态。
struct Renderer {
    /// 已完成的输出行。
    lines: Vec<String>,
    /// 当前段落的累积文本。
    paragraph: String,
    /// 当前段落的标题层级；0 表示正文。
    heading_level: usize,
    /// 是否位于表格内部。
    in_table: bool,
    /// 表格已完成的行。
    rows: Vec<Vec<String>>,
    /// 表格当前行已完成的单元格。
    row: Vec<String>,
    /// 表格当前单元格的累积文本。
    cell: String,
    /// `mc:Fallback` 嵌套深度。
    fallback_depth: usize,
}

impl Renderer {
    /// 空状态。
    fn new() -> Self {
        Self {
            lines: Vec::new(),
            paragraph: String::new(),
            heading_level: NO_HEADING,
            in_table: false,
            rows: Vec::new(),
            row: Vec::new(),
            cell: String::new(),
            fallback_depth: 0,
        }
    }

    /// 当前是否处于需要采集文本的区域。
    fn is_visible(&self) -> bool {
        self.fallback_depth == 0
    }

    /// 新段落开始；上一段若没收尾，先落盘。
    fn begin_paragraph(&mut self) {
        if !self.paragraph.is_empty() {
            self.flush_paragraph();
        }
        self.heading_level = NO_HEADING;
    }

    /// 段落结束：按标题层级生成 Markdown 行，或追加到表格单元格。
    fn flush_paragraph(&mut self) {
        let level = self.heading_level;
        self.heading_level = NO_HEADING;
        let raw = std::mem::take(&mut self.paragraph);
        let text = raw.trim_end();
        if self.in_table {
            if !text.trim().is_empty() {
                if !self.cell.is_empty() {
                    self.cell.push(' ');
                }
                self.cell.push_str(&text.replace('\n', " "));
            }
            return;
        }
        if text.trim().is_empty() {
            // 空段落只承担分段作用；连续空行收敛成一行，避免输出稀疏散行。
            if self.lines.last().is_some_and(|line| !line.is_empty()) {
                self.lines.push(String::new());
            }
            return;
        }
        for (index, piece) in text.split('\n').enumerate() {
            let piece = piece.trim();
            if piece.is_empty() {
                continue;
            }
            if level > NO_HEADING && index == 0 {
                self.lines.push(format!("{} {piece}", "#".repeat(level)));
            } else {
                self.lines.push(piece.to_string());
            }
        }
    }

    /// 进入表格。
    fn begin_table(&mut self) {
        self.flush_paragraph();
        self.in_table = true;
        self.rows.clear();
        self.row.clear();
        self.cell.clear();
    }

    /// 结束表格：首行当表头，输出标准 Markdown 管道表。
    fn flush_table(&mut self) {
        self.flush_paragraph();
        self.flush_row();
        self.in_table = false;
        if self.rows.is_empty() {
            return;
        }
        // 列数按最宽的一行算，短行补空单元格，保证表格结构不塌。
        let columns = self.rows.iter().map(Vec::len).max().unwrap_or(0);
        if columns == 0 {
            self.rows.clear();
            return;
        }
        for (index, row) in self.rows.iter().enumerate() {
            let mut line = String::from("|");
            for column in 0..columns {
                let cell = row.get(column).map(String::as_str).unwrap_or("");
                line.push(' ');
                line.push_str(&cell.replace(TABLE_CELL_ESCAPE, "\\|"));
                line.push_str(" |");
            }
            self.lines.push(line);
            if index == 0 {
                self.lines.push(format!("|{}", " --- |".repeat(columns)));
            }
        }
        self.lines.push(String::new());
        self.rows.clear();
    }

    /// 新表格行。
    fn begin_row(&mut self) {
        self.row.clear();
        self.cell.clear();
    }

    /// 表格行结束。
    fn flush_row(&mut self) {
        if self.row.is_empty() && self.cell.trim().is_empty() {
            return;
        }
        if !self.cell.trim().is_empty() {
            self.row.push(self.cell.trim().to_string());
        }
        self.cell.clear();
        if !self.row.is_empty() {
            self.rows.push(std::mem::take(&mut self.row));
        }
    }

    /// 新单元格。
    fn begin_cell(&mut self) {
        self.cell.clear();
    }

    /// 单元格结束。
    fn flush_cell(&mut self) {
        let cell = self.cell.trim().to_string();
        self.cell.clear();
        self.row.push(cell);
    }

    /// 收尾：去掉末尾空行后合并。
    fn finish(mut self) -> String {
        while self.lines.last().is_some_and(String::is_empty) {
            self.lines.pop();
        }
        self.lines.join("\n")
    }
}

/// 取标签属性值；`key` 必须出现在属性边界上，避免 `w:val` 命中 `w:value`。
fn attribute_value<'a>(tag_body: &'a str, key: &str) -> Option<&'a str> {
    let position = tag_body
        .match_indices(key)
        .find(|(index, _)| *index == 0 || tag_body.as_bytes()[index - 1].is_ascii_whitespace())
        .map(|(index, _)| index)?;
    let after = tag_body[position + key.len()..].strip_prefix('=')?;
    let quote = after.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let value = &after[1..];
    let end = value.find(quote)?;
    Some(&value[..end])
}

/// 把 Word 样式名映射成标题层级；非标题样式返回 `None`。
fn heading_level_for_style(style: &str) -> Option<usize> {
    let lower = style.trim().to_ascii_lowercase();
    if lower == TITLE_STYLE {
        return Some(1);
    }
    if lower == SUBTITLE_STYLE {
        return Some(2);
    }
    let digits = lower.strip_prefix(HEADING_STYLE_PREFIX)?.trim();
    let level: usize = digits.parse().ok()?;
    (1..=HEADING_MAX_LEVEL).contains(&level).then_some(level)
}

/// 解码 XML 常见实体；未知实体原样保留。
fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(index) = rest.find('&') {
        output.push_str(&rest[..index]);
        let tail = &rest[index..];
        let Some(end) = tail.find(';') else {
            output.push_str(tail);
            return output;
        };
        let entity = &tail[1..end];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            numeric if numeric.starts_with("#x") || numeric.starts_with("#X") => {
                u32::from_str_radix(&numeric[2..], 16).ok().and_then(char::from_u32)
            }
            numeric if numeric.starts_with('#') => {
                numeric[1..].parse::<u32>().ok().and_then(char::from_u32)
            }
            _ => None,
        };
        match decoded {
            Some(character) => output.push(character),
            // 未知实体保持原样，宁可留下字面量也不吞内容。
            None => output.push_str(&tail[..=end]),
        }
        rest = &tail[end + 1..];
    }
    output.push_str(rest);
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造 stored 条目 ZIP；CRC 字段填 0，读取路径不校验 CRC。
    fn build_stored_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut output: Vec<u8> = Vec::new();
        let mut directory: Vec<u8> = Vec::new();
        for (name, payload) in files {
            let local_offset = output.len() as u32;
            output.extend_from_slice(&[0x50, 0x4B, 0x03, 0x04]);
            output.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            output.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            output.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            output.extend_from_slice(&(name.len() as u16).to_le_bytes());
            output.extend_from_slice(&[0, 0]);
            output.extend_from_slice(name.as_bytes());
            output.extend_from_slice(payload);

            directory.extend_from_slice(&[0x50, 0x4B, 0x01, 0x02]);
            directory.extend_from_slice(&[20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            directory.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            directory.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            directory.extend_from_slice(&(name.len() as u16).to_le_bytes());
            directory.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0]);
            directory.extend_from_slice(&[0, 0, 0, 0]);
            directory.extend_from_slice(&local_offset.to_le_bytes());
            directory.extend_from_slice(name.as_bytes());
        }
        let directory_offset = output.len() as u32;
        output.extend_from_slice(&directory);
        output.extend_from_slice(&[0x50, 0x4B, 0x05, 0x06]);
        output.extend_from_slice(&[0, 0, 0, 0]);
        output.extend_from_slice(&(files.len() as u16).to_le_bytes());
        output.extend_from_slice(&(files.len() as u16).to_le_bytes());
        output.extend_from_slice(&(directory.len() as u32).to_le_bytes());
        output.extend_from_slice(&directory_offset.to_le_bytes());
        output.extend_from_slice(&[0, 0]);
        output
    }

    /// 最小 DOCX：标题、两个正文段落、实体、表格。
    fn sample_docx() -> Vec<u8> {
        let xml = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            "<w:body>",
            r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>DOCX 标题</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>第一段落 zzdocxalpha &amp; 实体</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>第二段落</w:t></w:r><w:r><w:tab/><w:t>制表后</w:t></w:r></w:p>"#,
            r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>名称</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:r><w:t>取值</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"<w:tr><w:tc><w:p><w:r><w:t>模式</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:r><w:t>zzdocxtable</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            "</w:body></w:document>"
        );
        build_stored_zip(&[("word/document.xml", xml.as_bytes())])
    }

    #[test]
    fn renders_headings_paragraphs_and_tables() {
        let markdown = extract_markdown(&sample_docx()).unwrap();
        assert!(markdown.contains("# DOCX 标题"));
        assert!(markdown.contains("第一段落 zzdocxalpha & 实体"));
        assert!(markdown.contains("第二段落\t制表后"));
        assert!(markdown.contains("| 名称 | 取值 |"));
        assert!(markdown.contains("| --- | --- |"));
        assert!(markdown.contains("| 模式 | zzdocxtable |"));
    }

    #[test]
    fn rejects_non_docx_zip() {
        let zip = build_stored_zip(&[("readme.txt", b"not a docx")]);
        assert_eq!(extract_markdown(&zip), Err(DocxError::MissingBody));
    }

    #[test]
    fn rejects_empty_body() {
        let xml = r#"<w:document xmlns:w="x"><w:body></w:body></w:document>"#;
        let zip = build_stored_zip(&[("word/document.xml", xml.as_bytes())]);
        assert_eq!(extract_markdown(&zip), Err(DocxError::NoContent));
    }

    #[test]
    fn decodes_numeric_entities() {
        assert_eq!(decode_entities("a&#65;b&#x42;c"), "aAbBc");
        assert_eq!(decode_entities("a&unknown;b"), "a&unknown;b");
    }

    #[test]
    fn maps_style_names_to_levels() {
        assert_eq!(heading_level_for_style("Heading3"), Some(3));
        assert_eq!(heading_level_for_style("heading 2"), Some(2));
        assert_eq!(heading_level_for_style("Title"), Some(1));
        assert_eq!(heading_level_for_style("Subtitle"), Some(2));
        assert_eq!(heading_level_for_style("Heading9"), None);
        assert_eq!(heading_level_for_style("Normal"), None);
    }
}
