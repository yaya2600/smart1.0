//! PDF 抽取：把页面内容流里的文本算子还原成 Markdown 形态文本。
//!
//! 为什么手写而不是引 PDF 库：知识库导入只需要「按页拿文字」这一件事，
//! 不需要渲染、字体嵌入、注释或表单；同时仓库约束是「导入功能不新增依赖」。
//! 这里实现的是 PDF 的一个可读子集：
//! 1. 线性扫间接对象（`N G obj ... endobj`），识别 `/Type /Page` 页面对象；
//! 2. 按页面对象里的 `/Contents` 引用取出内容流，`/FlateDecode` 走自带的
//!    RFC 1951 解压（[`super::inflate`]）；
//! 3. 内容流里只认文本算子：`Tj` / `TJ` / `'` / `"`，并把 `Td` / `TD` / `Tm` /
//!    `T*` / `ET` 当作换行信号；
//! 4. 每页输出前缀 `## 第 N 页`，交给 `parse.rs` 当二级标题切块。
//!
//! 已知局限（都属于「不影响可读文本导入」的范围）：
//! 1. 不做字体 CMap / ToUnicode 解码——CJK 等 CID 字体的 PDF 可能抽出乱码，
//!    这类文件应在外部先转成文本；ASCII / WinAnsi 文本正常；
//! 2. 页面顺序按页面对象在文件中的出现顺序排；绝大多数生成器与阅读顺序一致，
//!    极端嵌套页面树可能错位；
//! 3. 只解 `/FlateDecode`；带 `/ASCII85Decode` 等其他滤镜的流会被跳过；
//! 4. 不解析交叉引用表与加密字典——加密 PDF 抽不出文本时按「无文本」处理。

use super::KNOWLEDGE_IMPORT_MAX_FILE_BYTES;
use super::inflate::{InflateError, inflate_raw};

/// PDF 文件头标识；缺失即判定不是 PDF。
const PDF_HEADER: &[u8] = b"%PDF-";
/// 间接对象起始关键字。
const OBJECT_KEYWORD: &[u8] = b"obj";
/// 间接对象结束关键字。
const OBJECT_END_KEYWORD: &[u8] = b"endobj";
/// 内容流起始关键字。
const STREAM_KEYWORD: &[u8] = b"stream";
/// 内容流结束关键字。
const STREAM_END_KEYWORD: &[u8] = b"endstream";
/// 页面对象类型键。
const TYPE_KEY: &[u8] = b"/Type";
/// 页面对象类型值（不含 `/Pages`，两者前缀相同，需要额外排除尾字母 `s`）。
const PAGE_TYPE_VALUE: &[u8] = b"/Page";
/// 页面内容引用键。
const CONTENTS_KEY: &[u8] = b"/Contents";
/// 滤镜键。
const FILTER_KEY: &[u8] = b"/Filter";
/// 唯一支持的滤镜名。
const FLATE_FILTER: &[u8] = b"/FlateDecode";
/// 内联图片起始算子。
const INLINE_IMAGE_BEGIN: &str = "ID";
/// 内联图片结束算子。
const INLINE_IMAGE_END: &str = "EI";
/// 页面面包屑模板；`{}` 处填页码。
const PAGE_BREADCRUMB: &str = "## 第 {} 页";
/// zlib 头的压缩方法位：低 4 位为 8 表示 deflate。
const ZLIB_DEFLATE_METHOD: u8 = 8;
/// zlib 头校验模数（RFC 1950：CMF*256 + FLG 必须是 31 的倍数）。
const ZLIB_CHECK_MODULUS: u16 = 31;
/// zlib 头长度。
const ZLIB_HEADER_BYTES: usize = 2;
/// UTF-16 大端字节序标记。
const UTF16_BE_BOM: [u8; 2] = [0xFE, 0xFF];
/// UTF-16 小端字节序标记。
const UTF16_LE_BOM: [u8; 2] = [0xFF, 0xFE];

/// PDF 抽取失败原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PdfError {
    /// 文件头不是 `%PDF-`，通常是把别的文件改了扩展名。
    NotPdf,
    /// 能认出 PDF，但所有内容流里都没有可读文本（扫描件、纯图片页、加密页）。
    NoText,
    /// 解压失败；调用方按「单流失败不影响整篇」处理时会跳过该流。
    Inflate(InflateError),
}

impl std::fmt::Display for PdfError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotPdf => write!(formatter, "不是 PDF 文件（缺少 %PDF- 文件头）"),
            Self::NoText => {
                write!(formatter, "PDF 内容流里没有可导入的文本（可能是扫描件或加密文件）")
            }
            Self::Inflate(error) => write!(formatter, "PDF 内容流解压失败: {error}"),
        }
    }
}

impl From<InflateError> for PdfError {
    fn from(error: InflateError) -> Self {
        Self::Inflate(error)
    }
}

/// 一个间接对象在文件中的位置摘要。
struct PdfObject {
    /// 对象编号；`/Contents` 引用用它对齐。
    number: u32,
    /// 对象字典正文起点（`obj` 之后）。
    body_start: usize,
    /// 对象字典正文终点（`stream` 关键字起点；无流时为 `endobj` 起点）。
    body_end: usize,
    /// 内容流原始字节范围（已跳过 `stream` 后的换行）；无流为 `None`。
    stream: Option<(usize, usize)>,
}

/// 抽取 PDF 文本，返回 Markdown 形态文本。
pub(crate) fn extract_markdown(bytes: &[u8]) -> Result<String, PdfError> {
    if find_bytes(bytes, PDF_HEADER).is_none() {
        return Err(PdfError::NotPdf);
    }
    let objects = scan_objects(bytes);
    // 先按页面对象收文本；扫描不到页面树时退化成「每个有文本的流算一页」。
    let page_numbers: Vec<u32> = objects
        .iter()
        .filter(|object| dict_is_page(&bytes[object.body_start..object.body_end]))
        .map(|object| object.number)
        .collect();

    let mut pages: Vec<String> = Vec::new();
    if !page_numbers.is_empty() {
        for number in page_numbers {
            let Some(page) = objects.iter().find(|object| object.number == number) else {
                continue;
            };
            let dictionary = &bytes[page.body_start..page.body_end];
            let mut page_text = String::new();
            // /Contents 可以是单个引用，也可以是引用数组；按出现顺序拼接。
            for content_number in dict_contents_refs(dictionary) {
                if let Some(content) = objects.iter().find(|object| object.number == content_number)
                    && let Some(text) = decode_object_text(bytes, content)
                {
                    page_text.push_str(&text);
                }
            }
            // 少数生成器把内容流直接塞进页面对象；顺带兜一下。
            if page_text.trim().is_empty()
                && let Some(text) = decode_object_text(bytes, page)
            {
                page_text = text;
            }
            if !page_text.trim().is_empty() {
                pages.push(page_text);
            }
        }
    }

    if pages.is_empty() {
        // 退化路径：没有识别到页面对象（例如被线性化或用了增量更新），
        // 就把每个能抽出文本的流按文件顺序当一页。
        for object in &objects {
            if object.stream.is_none() {
                continue;
            }
            if let Some(text) = decode_object_text(bytes, object)
                && !text.trim().is_empty()
            {
                pages.push(text);
            }
        }
    }

    if pages.is_empty() {
        return Err(PdfError::NoText);
    }

    let mut markdown = String::new();
    for (index, page) in pages.iter().enumerate() {
        if !markdown.is_empty() {
            markdown.push('\n');
        }
        markdown.push_str(&PAGE_BREADCRUMB.replace("{}", &(index + 1).to_string()));
        markdown.push('\n');
        markdown.push_str(page.trim_end());
        markdown.push('\n');
    }
    Ok(markdown)
}

/// 扫出所有间接对象；流数据内部出现的 `obj` / `endobj` 会由边界检查过滤。
fn scan_objects(bytes: &[u8]) -> Vec<PdfObject> {
    let mut objects = Vec::new();
    let mut cursor = 0usize;
    while let Some(position) = find_bytes(&bytes[cursor..], OBJECT_KEYWORD) {
        let keyword_at = cursor + position;
        // `endobj` 里的 `obj` 前面是字母 `d`，不是空白；只接受 `N G obj` 形态。
        let valid_prefix = keyword_at > 0 && bytes[keyword_at - 1].is_ascii_whitespace();
        if !valid_prefix {
            cursor = keyword_at + OBJECT_KEYWORD.len();
            continue;
        }
        let Some((number, body_start)) = parse_object_header(bytes, keyword_at) else {
            cursor = keyword_at + OBJECT_KEYWORD.len();
            continue;
        };
        let (body_end, stream, next_cursor) = scan_object_body(bytes, body_start);
        objects.push(PdfObject { number, body_start, body_end, stream });
        cursor = next_cursor;
    }
    objects
}

/// 从 `obj` 关键字位置向前解析「对象编号 代号」，返回编号与正文起点。
fn parse_object_header(bytes: &[u8], keyword_at: usize) -> Option<(u32, usize)> {
    // 关键字前一个字符是空白，再往前是代号（可能有多个数字），再往前是编号。
    let mut index = keyword_at.checked_sub(1)?;
    while index > 0 && bytes[index].is_ascii_whitespace() {
        index -= 1;
    }
    if !bytes[index].is_ascii_digit() {
        return None;
    }
    while index > 0 && bytes[index - 1].is_ascii_digit() {
        index -= 1;
    }
    let generation_start = index;
    while index > 0 && bytes[index - 1].is_ascii_whitespace() {
        index -= 1;
    }
    if index == 0 || !bytes[index - 1].is_ascii_digit() {
        return None;
    }
    let mut number_end = index;
    while number_end > 0 && bytes[number_end - 1].is_ascii_digit() {
        number_end -= 1;
    }
    let number_text = std::str::from_utf8(&bytes[number_end..generation_start]).ok()?;
    let number = number_text.trim().parse::<u32>().ok()?;
    Some((number, keyword_at + OBJECT_KEYWORD.len()))
}

/// 扫描对象正文，返回（字典终点、流范围、下一个扫描位置）。
fn scan_object_body(bytes: &[u8], body_start: usize) -> (usize, Option<(usize, usize)>, usize) {
    let endobj_at =
        find_bytes(&bytes[body_start..], OBJECT_END_KEYWORD).map(|position| body_start + position);
    let stream_at = find_stream_keyword(bytes, body_start);

    // 有合法 `stream` 且位于 `endobj` 之前，才按「带流对象」处理。
    if let Some(stream_keyword) = stream_at
        && endobj_at.is_none_or(|end| stream_keyword < end)
    {
        let data_start = stream_data_start(bytes, stream_keyword);
        if let Some(endstream_at) = find_bytes(&bytes[data_start..], STREAM_END_KEYWORD) {
            let data_end = data_start + endstream_at;
            let trimmed_end = trim_stream_tail(bytes, data_start, data_end);
            let after_stream = data_end + STREAM_END_KEYWORD.len();
            let next_cursor = find_bytes(&bytes[after_stream..], OBJECT_END_KEYWORD)
                .map(|position| after_stream + position + OBJECT_END_KEYWORD.len())
                .unwrap_or(after_stream);
            return (stream_keyword, Some((data_start, trimmed_end)), next_cursor);
        }
    }

    match endobj_at {
        Some(position) => (position, None, position + OBJECT_END_KEYWORD.len()),
        None => (bytes.len(), None, bytes.len()),
    }
}

/// 找 `stream` 关键字：前一个字节必须是空白或 `>`，后一个字节必须是换行。
fn find_stream_keyword(bytes: &[u8], from: usize) -> Option<usize> {
    let mut cursor = from;
    while let Some(position) = find_bytes(&bytes[cursor..], STREAM_KEYWORD) {
        let keyword_at = cursor + position;
        let before_ok = keyword_at > 0 && {
            let before = bytes[keyword_at - 1];
            before.is_ascii_whitespace() || before == b'>'
        };
        let after = keyword_at + STREAM_KEYWORD.len();
        let after_ok = after < bytes.len() && (bytes[after] == b'\r' || bytes[after] == b'\n');
        if before_ok && after_ok {
            return Some(keyword_at);
        }
        cursor = keyword_at + STREAM_KEYWORD.len();
    }
    None
}

/// `stream` 关键字后先是一个换行（`\r\n` 或 `\n`），数据从换行之后开始。
fn stream_data_start(bytes: &[u8], stream_keyword: usize) -> usize {
    let mut index = stream_keyword + STREAM_KEYWORD.len();
    if index < bytes.len() && bytes[index] == b'\r' {
        index += 1;
    }
    if index < bytes.len() && bytes[index] == b'\n' {
        index += 1;
    }
    index
}

/// `endstream` 前通常带一个换行，把它从数据尾部去掉。
fn trim_stream_tail(bytes: &[u8], start: usize, end: usize) -> usize {
    let mut trimmed = end;
    while trimmed > start && (bytes[trimmed - 1] == b'\r' || bytes[trimmed - 1] == b'\n') {
        trimmed -= 1;
    }
    trimmed
}

/// 判断对象字典是不是页面对象（`/Type /Page`，同时排除 `/Pages`）。
fn dict_is_page(dictionary: &[u8]) -> bool {
    let mut cursor = 0usize;
    while let Some(position) = find_bytes(&dictionary[cursor..], TYPE_KEY) {
        let after_key = cursor + position + TYPE_KEY.len();
        let rest = trim_leading_whitespace(&dictionary[after_key..]);
        if rest.starts_with(PAGE_TYPE_VALUE) {
            let tail = &rest[PAGE_TYPE_VALUE.len()..];
            // `/Pages` 与 `/Page` 前缀相同，看紧跟的字符是不是字母。
            if !tail.first().is_some_and(|byte| byte.is_ascii_alphanumeric()) {
                return true;
            }
        }
        cursor = after_key;
    }
    false
}

/// 解析 `/Contents`：返回内容流对象编号数组，单个引用与数组都支持。
fn dict_contents_refs(dictionary: &[u8]) -> Vec<u32> {
    let Some(position) = find_bytes(dictionary, CONTENTS_KEY) else {
        return Vec::new();
    };
    let mut rest = &dictionary[position + CONTENTS_KEY.len()..];
    rest = trim_leading_whitespace(rest);
    let mut numbers = Vec::new();
    if rest.first() == Some(&b'[') {
        rest = &rest[1..];
        loop {
            rest = trim_leading_whitespace(rest);
            if rest.first() == Some(&b']') || rest.is_empty() {
                break;
            }
            let Some((number, consumed)) = parse_reference(rest) else {
                break;
            };
            numbers.push(number);
            rest = &rest[consumed..];
        }
    } else if let Some((number, _)) = parse_reference(rest) {
        numbers.push(number);
    }
    numbers
}

/// 从正文里读一个 `N G R` 引用，返回对象编号与消耗的字节数。
fn parse_reference(bytes: &[u8]) -> Option<(u32, usize)> {
    let (number, after_number) = parse_u32(bytes)?;
    let mut index = after_number;
    index = skip_whitespace(bytes, index);
    let (_, after_generation) = parse_u32(&bytes[index..])?;
    index += after_generation;
    index = skip_whitespace(bytes, index);
    if bytes.get(index) != Some(&b'R') {
        return None;
    }
    Some((number, index + 1))
}

/// 读一段十进制无符号整数，返回数值与消耗字节数。
fn parse_u32(bytes: &[u8]) -> Option<(u32, usize)> {
    let mut index = 0usize;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        index += 1;
    }
    if index == 0 {
        return None;
    }
    let text = std::str::from_utf8(&bytes[..index]).ok()?;
    Some((text.parse().ok()?, index))
}

/// 解一个对象的流并抽文本；无文本、被跳过或不支持时返回 `None`。
fn decode_object_text(bytes: &[u8], object: &PdfObject) -> Option<String> {
    let (data_start, data_end) = object.stream?;
    let dictionary = &bytes[object.body_start..object.body_end];
    let data = &bytes[data_start..data_end];
    let decoded = if dictionary_uses_flate(dictionary) {
        match inflate_stream(data) {
            Ok(value) => value,
            // 单个流解压失败不应毁掉整篇：跳过它，其余页面照常导入。
            Err(_) => return None,
        }
    } else if dictionary_uses_other_filter(dictionary) {
        // 非 Flate 滤镜（如 ASCII85）不在本节实现范围内，跳过。
        return None;
    } else {
        data.to_vec()
    };
    let text = extract_stream_text(&decoded);
    if text.trim().is_empty() { None } else { Some(text) }
}

/// 字典里是否声明了 `/FlateDecode`（数组形态 `/Filter [/FlateDecode]` 同样命中）。
fn dictionary_uses_flate(dictionary: &[u8]) -> bool {
    find_bytes(dictionary, FLATE_FILTER).is_some()
}

/// 字典里出现 `/Filter` 但没出现 `/FlateDecode` 时，说明用了别的滤镜。
fn dictionary_uses_other_filter(dictionary: &[u8]) -> bool {
    find_bytes(dictionary, FILTER_KEY).is_some() && !dictionary_uses_flate(dictionary)
}

/// 解压内容流；PDF 的 `/FlateDecode` 实际是 zlib 包装，需先跳过 2 字节头。
fn inflate_stream(data: &[u8]) -> Result<Vec<u8>, InflateError> {
    let raw = if data.len() >= ZLIB_HEADER_BYTES
        && data[0] & 0x0f == ZLIB_DEFLATE_METHOD
        && u16::from_be_bytes([data[0], data[1]]).is_multiple_of(ZLIB_CHECK_MODULUS)
    {
        &data[ZLIB_HEADER_BYTES..]
    } else {
        data
    };
    inflate_raw(raw, KNOWLEDGE_IMPORT_MAX_FILE_BYTES as usize)
}

/// 内容流文本抽取：识别字符串字面量、十六进制串与文本算子。
fn extract_stream_text(data: &[u8]) -> String {
    let mut sink = TextSink::default();
    let mut index = 0usize;
    while index < data.len() {
        let byte = data[index];
        if byte.is_ascii_whitespace() {
            index += 1;
            continue;
        }
        if byte == b'%' {
            // PDF 注释：到行尾为止。
            while index < data.len() && data[index] != b'\n' && data[index] != b'\r' {
                index += 1;
            }
            continue;
        }
        if byte == b'(' {
            let (value, next) = parse_literal_string(data, index);
            sink.push_string(value);
            index = next;
            continue;
        }
        if byte == b'<' {
            if data.get(index + 1) == Some(&b'<') {
                // 内容流里的字典（如 `BDC` 属性）整段跳过，避免把键名当文本。
                index += 2;
                continue;
            }
            let (value, next) = parse_hex_string(data, index);
            sink.push_string(value);
            index = next;
            continue;
        }
        if byte == b'/' {
            // 资源名（字体、颜色空间等）不是正文，跳过。
            index += 1;
            while index < data.len() && !is_token_delimiter(data[index]) {
                index += 1;
            }
            continue;
        }
        if is_token_delimiter(byte) {
            // 数组 / 字典边界：不影响已经收集的字符串。
            index += 1;
            continue;
        }
        // 普通 token：数字、算子或关键字。
        let start = index;
        while index < data.len() && !is_token_delimiter(data[index]) {
            index += 1;
        }
        let token = &data[start..index];
        // 数字（含 TJ 的字距调整与负号）不是命令，不能清掉待输出字符串。
        let is_number = !token.is_empty()
            && token.iter().all(|value| {
                value.is_ascii_digit() || *value == b'.' || *value == b'-' || *value == b'+'
            });
        if is_number {
            continue;
        }
        let Ok(keyword) = std::str::from_utf8(token) else {
            sink.discard_pending();
            continue;
        };
        match keyword {
            "Tj" | "TJ" => sink.flush(false),
            "'" | "\"" => sink.flush(true),
            "Td" | "TD" | "T*" | "Tm" | "ET" | "BT" => sink.request_break(),
            INLINE_IMAGE_BEGIN => {
                // 内联图片：`BI ... ID <二进制> EI`，跳过二进制段，防乱码混进正文。
                index = skip_inline_image(data, index);
            }
            _ => sink.discard_pending(),
        }
    }
    sink.finish()
}

/// 文本累积状态机：字符串先攒着，遇到文本算子再一次性落到输出。
#[derive(Default)]
struct TextSink {
    /// 已产出的正文。
    output: String,
    /// 自上一个算子以来收集到的字符串片段。
    pending: Vec<Vec<u8>>,
    /// 下一个文本是否要另起一行。
    break_before_next: bool,
}

impl TextSink {
    /// 收集一个字符串片段。
    fn push_string(&mut self, value: Vec<u8>) {
        if !value.is_empty() {
            self.pending.push(value);
        }
    }

    /// 丢弃不属于文本算子的字符串，避免污染后面的输出。
    fn discard_pending(&mut self) {
        self.pending.clear();
    }

    /// 标记「下一个文本另起一行」。
    fn request_break(&mut self) {
        if !self.output.is_empty() {
            self.break_before_next = true;
        }
    }

    /// 把待输出字符串落到正文；`force_break` 供 `'` / `"` 这类换行算子使用。
    fn flush(&mut self, force_break: bool) {
        if self.pending.is_empty() {
            return;
        }
        if (force_break || self.break_before_next)
            && !self.output.is_empty()
            && !self.output.ends_with('\n')
        {
            self.output.push('\n');
        }
        self.break_before_next = false;
        for value in self.pending.drain(..) {
            self.output.push_str(&decode_pdf_string(&value));
        }
    }

    /// 收尾：把最后一个算子之后的字符串也落下来，并整理行尾空白。
    fn finish(mut self) -> String {
        self.flush(false);
        let mut cleaned = String::with_capacity(self.output.len());
        for line in self.output.split('\n') {
            cleaned.push_str(line.trim_end());
            cleaned.push('\n');
        }
        cleaned
    }
}

/// 解析 `(...)` 字面量字符串；支持转义与嵌套括号。
fn parse_literal_string(data: &[u8], open_at: usize) -> (Vec<u8>, usize) {
    let mut value = Vec::new();
    let mut depth = 0usize;
    let mut index = open_at;
    while index < data.len() {
        let byte = data[index];
        if byte == b'\\' {
            let (escaped, next) = parse_string_escape(data, index);
            value.extend_from_slice(&escaped);
            index = next;
            continue;
        }
        if byte == b'(' {
            depth += 1;
            if depth > 1 {
                value.push(byte);
            }
            index += 1;
            continue;
        }
        if byte == b')' {
            depth -= 1;
            index += 1;
            if depth == 0 {
                break;
            }
            value.push(byte);
            continue;
        }
        value.push(byte);
        index += 1;
    }
    (value, index)
}

/// 处理反斜杠转义；八进制按三位读，行尾续行直接丢弃。
fn parse_string_escape(data: &[u8], slash_at: usize) -> (Vec<u8>, usize) {
    let index = slash_at + 1;
    if index >= data.len() {
        return (Vec::new(), index);
    }
    let byte = data[index];
    let single = match byte {
        b'n' => Some(b'\n'),
        b'r' => Some(b'\r'),
        b't' => Some(b'\t'),
        b'b' => Some(0x08),
        b'f' => Some(0x0C),
        b'(' => Some(b'('),
        b')' => Some(b')'),
        b'\\' => Some(b'\\'),
        _ => None,
    };
    if let Some(value) = single {
        return (vec![value], index + 1);
    }
    if byte.is_ascii_digit() && byte < b'8' {
        let mut value = 0u32;
        let mut consumed = 0usize;
        while consumed < 3 && index + consumed < data.len() {
            let digit = data[index + consumed];
            if !(b'0'..=b'7').contains(&digit) {
                break;
            }
            value = value * 8 + u32::from(digit - b'0');
            consumed += 1;
        }
        return (vec![(value & 0xFF) as u8], index + consumed);
    }
    if byte == b'\r' || byte == b'\n' {
        // 行尾续行：反斜杠 + 换行表示「字符串继续」，不产生字符。
        if byte == b'\r' && data.get(index + 1) == Some(&b'\n') {
            return (Vec::new(), index + 2);
        }
        return (Vec::new(), index + 1);
    }
    // 未知转义：PDF 规范要求忽略反斜杠，保留原字符。
    (vec![byte], index + 1)
}

/// 解析 `<...>` 十六进制字符串；奇数位按末尾补 0 处理。
fn parse_hex_string(data: &[u8], open_at: usize) -> (Vec<u8>, usize) {
    let mut digits = Vec::new();
    let mut index = open_at + 1;
    while index < data.len() {
        let byte = data[index];
        index += 1;
        if byte == b'>' {
            break;
        }
        if byte.is_ascii_hexdigit() {
            digits.push(byte);
        }
    }
    if digits.len() % 2 == 1 {
        digits.push(b'0');
    }
    let mut value = Vec::with_capacity(digits.len() / 2);
    for pair in digits.chunks(2) {
        let high = hex_value(pair[0]);
        let low = hex_value(pair[1]);
        value.push((high << 4) | low);
    }
    (value, index)
}

/// 单个十六进制字符转数值；调用方保证只传十六进制字符。
fn hex_value(byte: u8) -> u8 {
    match byte {
        b'0'..=b'9' => byte - b'0',
        b'a'..=b'f' => byte - b'a' + 10,
        b'A'..=b'F' => byte - b'A' + 10,
        _ => 0,
    }
}

/// 把 PDF 字符串字节转成可读文本。
///
/// 优先按 UTF-8；带 BOM 的按 UTF-16 解码；其余按 Latin-1 逐字节映射。
/// 字体级的编码映射（CMap）不在本节实现范围内。
fn decode_pdf_string(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes[0..2] == UTF16_BE_BOM {
        let mut units = Vec::with_capacity((bytes.len() - 2) / 2);
        let mut index = 2;
        while index + 1 < bytes.len() {
            units.push(u16::from_be_bytes([bytes[index], bytes[index + 1]]));
            index += 2;
        }
        return String::from_utf16_lossy(&units);
    }
    if bytes.len() >= 2 && bytes[0..2] == UTF16_LE_BOM {
        let mut units = Vec::with_capacity((bytes.len() - 2) / 2);
        let mut index = 2;
        while index + 1 < bytes.len() {
            units.push(u16::from_le_bytes([bytes[index], bytes[index + 1]]));
            index += 2;
        }
        return String::from_utf16_lossy(&units);
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => bytes.iter().map(|byte| char::from(*byte)).collect(),
    }
}

/// 跳过内联图片：从 `ID` 之后找独立的 `EI` 关键字。
fn skip_inline_image(data: &[u8], from: usize) -> usize {
    let mut index = from;
    while index < data.len() {
        let Some(position) = find_bytes(&data[index..], INLINE_IMAGE_END.as_bytes()) else {
            return data.len();
        };
        let keyword_at = index + position;
        let before_ok = keyword_at > 0 && data[keyword_at - 1].is_ascii_whitespace();
        let after = keyword_at + INLINE_IMAGE_END.len();
        let after_ok = after >= data.len() || data[after].is_ascii_whitespace();
        if before_ok && after_ok {
            return after;
        }
        index = keyword_at + INLINE_IMAGE_END.len();
    }
    data.len()
}

/// 子串查找；找不到返回 `None`。
fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|window| window == needle)
}

/// 跳过前导空白。
fn trim_leading_whitespace(bytes: &[u8]) -> &[u8] {
    let skipped = skip_whitespace(bytes, 0);
    &bytes[skipped..]
}

/// 从指定下标起跳过空白，返回新下标。
fn skip_whitespace(bytes: &[u8], from: usize) -> usize {
    let mut index = from;
    while index < bytes.len() && bytes[index].is_ascii_whitespace() {
        index += 1;
    }
    index
}

/// PDF token 分隔符；与规范 §7.2.2 的 delimiters 对齐。
fn is_token_delimiter(byte: u8) -> bool {
    matches!(byte, b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%')
        || byte.is_ascii_whitespace()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 已验证的 raw deflate 向量：解压后是
    /// `BT /F1 12 Tf 72 720 Td (PDF flate ok zzdocpdfflate) Tj ET`。
    const FLATE_CONTENT: &str = "730a51d077335430345208495330375230373250084951d00870715348cb492c4955c8cf56a8aa4ac94f2e4849030b682a846429b8860000";

    /// 把十六进制字符串还原成字节。
    fn hex(text: &str) -> Vec<u8> {
        let digits: Vec<u8> = text.bytes().collect();
        digits.chunks(2).map(|pair| (hex_value(pair[0]) << 4) | hex_value(pair[1])).collect()
    }

    /// 构造一个最小 PDF：`pages` 里每项是一页的内容流原始字节。
    fn build_pdf(pages: &[Vec<u8>]) -> Vec<u8> {
        let mut objects: Vec<Vec<u8>> = Vec::new();
        let page_count = pages.len();
        let first_page_number = 3u32;
        // 页面对象与内容流对象交替排号：3=页面1, 4=内容1, 5=页面2, 6=内容2...
        let kids: Vec<String> = (0..page_count)
            .map(|index| format!("{} 0 R", first_page_number + index as u32 * 2))
            .collect();
        objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
        objects.push(
            format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), page_count)
                .into_bytes(),
        );
        for (index, page) in pages.iter().enumerate() {
            let page_number = first_page_number + index as u32 * 2;
            let content_number = page_number + 1;
            objects.push(
                format!("<< /Type /Page /Parent 2 0 R /Contents {content_number} 0 R >>")
                    .into_bytes(),
            );
            let mut content = format!("<< /Length {} >>\nstream\n", page.len()).into_bytes();
            content.extend_from_slice(page);
            content.extend_from_slice(b"\nendstream");
            objects.push(content);
        }

        let mut file = b"%PDF-1.4\n".to_vec();
        for (index, body) in objects.iter().enumerate() {
            file.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
            file.extend_from_slice(body);
            file.extend_from_slice(b"\nendobj\n");
        }
        file.extend_from_slice(b"trailer\n<< /Root 1 0 R >>\n%%EOF\n");
        file
    }

    #[test]
    fn extracts_plain_text_stream() {
        let page = b"BT /F1 12 Tf 72 720 Td (zzdocpdfplain) Tj ET".to_vec();
        let pdf = build_pdf(&[page]);
        let markdown = extract_markdown(&pdf).expect("应能抽出文本");
        assert!(markdown.contains("zzdocpdfplain"));
        assert!(markdown.contains("第 1 页"));
    }

    #[test]
    fn extracts_flate_text_stream() {
        let mut page =
            format!("<< /Filter /FlateDecode /Length {} >>\nstream\n", hex(FLATE_CONTENT).len())
                .into_bytes();
        page.extend_from_slice(&hex(FLATE_CONTENT));
        page.extend_from_slice(b"\nendstream");
        // build_pdf 会再包一层字典，这里直接手搓整份文件更贴近真实 PDF。
        let pdf = build_pdf_with_raw_content(&[page]);
        let markdown = extract_markdown(&pdf).expect("FlateDecode 流应能解压");
        assert!(markdown.contains("zzdocpdfflate"));
        assert!(markdown.contains("第 1 页"));
    }

    #[test]
    fn rejects_non_pdf_bytes() {
        assert_eq!(extract_markdown(b"not a pdf at all"), Err(PdfError::NotPdf));
    }

    #[test]
    fn reports_when_no_text_exists() {
        let pdf = build_pdf(&[b"0 0 m 100 100 l S".to_vec()]);
        assert_eq!(extract_markdown(&pdf), Err(PdfError::NoText));
    }

    #[test]
    fn decodes_literal_string_escapes() {
        let data = br"BT (a\)b\\c\101) Tj ET";
        let text = extract_stream_text(data);
        assert!(text.contains("a)b\\cA"));
    }

    /// 与 [`build_pdf`] 相同，但页面内容流已经是完整对象字典片段。
    fn build_pdf_with_raw_content(contents: &[Vec<u8>]) -> Vec<u8> {
        let mut objects: Vec<Vec<u8>> = Vec::new();
        let page_count = contents.len();
        let first_page_number = 3u32;
        let kids: Vec<String> = (0..page_count)
            .map(|index| format!("{} 0 R", first_page_number + index as u32 * 2))
            .collect();
        objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
        objects.push(
            format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), page_count)
                .into_bytes(),
        );
        for (index, content) in contents.iter().enumerate() {
            let page_number = first_page_number + index as u32 * 2;
            let content_number = page_number + 1;
            objects.push(
                format!("<< /Type /Page /Parent 2 0 R /Contents {content_number} 0 R >>")
                    .into_bytes(),
            );
            objects.push(content.clone());
        }
        let mut file = b"%PDF-1.4\n".to_vec();
        for (index, body) in objects.iter().enumerate() {
            file.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
            file.extend_from_slice(body);
            file.extend_from_slice(b"\nendobj\n");
        }
        file.extend_from_slice(b"trailer\n<< /Root 1 0 R >>\n%%EOF\n");
        file
    }
}
