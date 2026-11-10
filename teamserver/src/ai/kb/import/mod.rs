//! 文档导入（M5 · bead `.34`）：把 Markdown / 纯文本 / HTML / DOCX / PDF 拆块入库。
//!
//! 与 [`super::index`] 的代码索引分工：
//! - 代码索引按 60 行窗口切分，符号来自语法解析；
//! - 文档导入按标题分节、按表格整片切分，符号固定为「标题」，并把标题面包屑
//!   写进 `kb_chunk.symbol`，检索时能直接看出「这段属于哪一节」。
//!
//! 四件事在这里一次做完：
//! 1. 解析（[`parse`]）→ 段落块与标题符号；
//! 2. 敏感信息扫描 → 命中即进 `kb_import_quarantine`，正文不进正式切片；
//! 3. 入库事务 → 先删旧文档再插新文档，级联清掉旧切片、符号、向量与 FTS 行；
//! 4. 出境闸 → `kb_source.local_only = 1` 的来源，正文一律替换为占位符。
//!
//! 设计依据：`docs/AI-KNOWLEDGE-PLAN.md` §4.1（表结构）与 §11（隐私）。
//!
//! DOCX / PDF 属于二进制格式：先在 [`docx`] / [`pdf`] 内还原成 Markdown 形态，
//! 再走同一套敏感扫描、切块与引用回链，原始字节仅用于哈希与体积统计。

pub mod parse;

mod docx;
mod inflate;
mod pdf;
mod zip_reader;

use std::path::Path;
use std::time::UNIX_EPOCH;

use sqlx::SqlitePool;

use super::index::{KNOWLEDGE_STATUS_READY, KNOWLEDGE_TOKEN_CHARS_PER_TOKEN, sha256_hex, unix_now};
use super::schema::KnowledgeError;
use super::store::KnowledgeStore;
use parse::{ParsedDocument, parse_document};

/// 普通正文切片的种类标识；落 `kb_chunk.kind`。
pub const KNOWLEDGE_CHUNK_KIND_DOC: &str = "doc";
/// 表格切片的种类标识；落 `kb_chunk.kind`。
pub const KNOWLEDGE_CHUNK_KIND_TABLE: &str = "table";
/// 文档来源的类型标识；落 `kb_source.kind`。
pub const KNOWLEDGE_SOURCE_KIND_DOC: &str = "doc";
/// 隔离队列中「等待人工确认」的状态。
pub const QUARANTINE_STATUS_PENDING: &str = "pending";
/// 隔离队列中「人工确认放行」的状态。
pub const QUARANTINE_STATUS_RELEASED: &str = "released";
/// 单文件导入的绝对上限（32 MB）。
///
/// 来源自身还带 `max_bytes` 列（默认 2 GB），实际生效的是两者较小值：这条
/// 硬上限防的是「来源配置写太大 + 误指到一个巨型文件」把内存吃光。
pub const KNOWLEDGE_IMPORT_MAX_FILE_BYTES: u64 = 32 * 1024 * 1024;
/// `local_only` 来源出境时的占位正文；远程拿到的只能是这句话。
pub const KNOWLEDGE_LOCAL_ONLY_PLACEHOLDER: &str =
    "（该来源标记为仅本地，正文不随远程请求出境；请人工查看原文）";
/// 单次检索默认返回条数。
pub const KNOWLEDGE_SEARCH_DEFAULT_LIMIT: usize = 10;
/// 单次导入最多记录的敏感命中条数；防止一份大文件把隔离队列刷爆。
pub const SENSITIVE_MAX_FINDINGS: usize = 50;
/// AWS 访问密钥前缀长度（`AKIA`）。
const AWS_ACCESS_KEY_PREFIX_CHARS: usize = 4;
/// AWS 访问密钥前缀后的字符数（16 位大写字母或数字）。
const AWS_ACCESS_KEY_SUFFIX_CHARS: usize = 16;
/// 凭据赋值的最小值长度；短于此不判为泄露（避免 `token=x` 这类占位）。
const CREDENTIAL_MIN_VALUE_CHARS: usize = 6;
/// 私有密钥文件头里用于识别的片段。
const PRIVATE_KEY_MARKER: &str = "PRIVATE KEY-----";
/// 私有密钥文件头的起始片段。
const PRIVATE_KEY_BEGIN: &str = "-----BEGIN";
/// 凭据赋值左侧的键名，按小写比较。
const CREDENTIAL_KEYS: [&str; 4] = ["password", "passwd", "token", "secret"];
/// 敏感规则标识：AWS 访问密钥。
const SENSITIVE_RULE_AWS_KEY: &str = "aws-access-key";
/// 敏感规则标识：私有密钥块。
const SENSITIVE_RULE_PRIVATE_KEY: &str = "private-key-block";
/// 敏感规则标识：凭据赋值。
const SENSITIVE_RULE_CREDENTIAL: &str = "credential-assignment";
/// 引用串前缀。
pub const CITATION_PREFIX: &str = "[kb:";
/// 引用串后缀。
const CITATION_SUFFIX: &str = "]";
/// 引用串中「文档路径」与「切片序号」的分隔符。
const CITATION_ORDINAL_SEPARATOR: char = '#';
/// 引用串中来源名与文档路径的分隔符。
const CITATION_PATH_SEPARATOR: char = '/';

/// 文档格式；决定解析器走哪条路径。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportFormat {
    /// Markdown：认 ATX 标题，表格整片入库。
    Markdown,
    /// 纯文本：不认标题，整篇按窗口切块。
    Text,
    /// HTML：先粗转 Markdown 再走同一套块解析。
    Html,
    /// DOCX：解 ZIP 取 `word/document.xml`，按标题/段落/表格还原成 Markdown 形态。
    Docx,
    /// PDF：逐页抽取内容流文本，每页插「## 第 N 页」面包屑。
    Pdf,
}

impl ImportFormat {
    /// 按文件扩展名判定格式；未知扩展名按纯文本处理（宁可少解析，不报错）。
    pub fn from_path(path: &str) -> Self {
        let extension = Path::new(path)
            .extension()
            .and_then(|value| value.to_str())
            .map(|value| value.to_ascii_lowercase());
        match extension.as_deref() {
            Some("md") | Some("markdown") => Self::Markdown,
            Some("html") | Some("htm") => Self::Html,
            Some("docx") => Self::Docx,
            Some("pdf") => Self::Pdf,
            _ => Self::Text,
        }
    }

    /// 落 `kb_document.lang` 的稳定标识。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Markdown => "markdown",
            Self::Text => "text",
            Self::Html => "html",
            Self::Docx => "docx",
            Self::Pdf => "pdf",
        }
    }
}

/// 一次导入的入参。
#[derive(Debug, Clone)]
pub struct ImportRequest<'a> {
    /// 来源标识；对应 `kb_source.id`，例如 `docs:handbook`。
    pub source_id: &'a str,
    /// 相对路径；写进 `kb_document.path`，引用串里也用它。
    pub path: &'a str,
    /// 磁盘绝对路径；正文只从这里读一次。
    pub absolute: &'a Path,
    /// 解析格式；不确定时用 [`ImportFormat::from_path`]。
    pub format: ImportFormat,
    /// 是否把来源标记为「仅本地」；为真时正文不随远程请求出境。
    pub local_only: bool,
    /// 标题兜底；`None` 时取文件名（不含扩展名）。
    pub fallback_title: Option<&'a str>,
}

/// 一次导入的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportSummary {
    /// 新文档主键；被隔离时为 `None`。
    pub document_id: Option<String>,
    /// 文档标题（落 `kb_document.title`）。
    pub title: String,
    /// 写入的切片数。
    pub chunks: usize,
    /// 写入的标题符号数。
    pub symbols: usize,
    /// 本次进隔离队列的命中条数。
    pub quarantined: usize,
    /// 是否真的入库；命中敏感规则时为 false。
    pub imported: bool,
}

/// 一条检索命中。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    /// 文档相对路径。
    pub path: String,
    /// 切片序号；引用串里的 `#<ordinal>`。
    pub ordinal: i64,
    /// 切片种类：`doc` / `table` / `window`。
    pub kind: String,
    /// 标题面包屑；代码切片为 `None`。
    pub symbol: Option<String>,
    /// 起始行（1 起算）。
    pub start_line: usize,
    /// 结束行（1 起算）。
    pub end_line: usize,
    /// 切片正文。
    pub text: String,
    /// 命中方式：标题还是正文。
    pub matched: SearchMatch,
}

/// 检索命中的来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchMatch {
    /// 命中标题面包屑。
    Symbol,
    /// 命中正文。
    Text,
}

/// 引用定位结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CitationTarget {
    /// 起始行（1 起算）。
    pub start_line: usize,
    /// 结束行（1 起算）。
    pub end_line: usize,
    /// 切片正文。
    pub text: String,
}

/// 隔离队列条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuarantineEntry {
    /// 自增主键。
    pub id: i64,
    /// 文档相对路径。
    pub path: String,
    /// 命中的规则标识。
    pub rule: String,
    /// 掩码后的片段；不含原始秘密。
    pub excerpt: String,
    /// 入队时间（Unix 秒）。
    pub at: i64,
    /// `pending` / `released`。
    pub status: String,
}

/// 出境用的切片。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteChunk {
    /// 文档相对路径。
    pub path: String,
    /// 切片序号。
    pub ordinal: i64,
    /// 正文；`redacted` 为真时是占位符。
    pub text: String,
    /// 是否因 `local_only` 被脱敏。
    pub redacted: bool,
}

/// 导入一份文档。
///
/// 顺序固定：量体积 → 读正文 → 扫敏感 → 解析 → 单事务替换旧文档。
/// 任一步失败都不留半套数据；旧索引在事务提交前保持可见。
pub async fn import_document(
    store: &KnowledgeStore,
    request: &ImportRequest<'_>,
) -> Result<ImportSummary, KnowledgeError> {
    let metadata = tokio::fs::metadata(request.absolute).await?;
    let max_bytes = register_source(
        store.pool(),
        request.source_id,
        request.local_only,
        KNOWLEDGE_SOURCE_KIND_DOC,
    )
    .await?;
    let limit = max_bytes.min(KNOWLEDGE_IMPORT_MAX_FILE_BYTES);
    if metadata.len() > limit {
        return Err(KnowledgeError::Policy(format!(
            "文件 {} 有 {} 字节，超过来源上限 {} 字节",
            request.path,
            metadata.len(),
            limit
        )));
    }

    let bytes = tokio::fs::read(request.absolute).await?;
    // 二进制格式先还原成 Markdown 形态文本，后续敏感扫描与切块走同一条路径；
    // 原始字节仍用于入库哈希与体积统计。
    let text = match request.format {
        ImportFormat::Docx => docx::extract_markdown(&bytes)
            .map_err(|error| KnowledgeError::Policy(format!("DOCX 抽取失败: {error}")))?,
        ImportFormat::Pdf => pdf::extract_markdown(&bytes)
            .map_err(|error| KnowledgeError::Policy(format!("PDF 抽取失败: {error}")))?,
        _ => String::from_utf8_lossy(&bytes).into_owned(),
    };
    let fallback_title =
        request.fallback_title.map(str::to_string).unwrap_or_else(|| file_stem(request.path));
    let parsed = parse_document(&text, request.format, &fallback_title);

    let findings = scan_sensitive(&text);
    if !findings.is_empty() {
        let quarantined = quarantine_document(store, request, &findings).await?;
        tracing::warn!(
            source_id = request.source_id,
            path = request.path,
            hits = quarantined,
            "文档命中敏感规则，已进隔离队列，正文未入库"
        );
        return Ok(ImportSummary {
            document_id: None,
            title: parsed.title,
            chunks: 0,
            symbols: 0,
            quarantined,
            imported: false,
        });
    }

    let summary = store_parsed_document(store, request, &parsed, &bytes, &metadata).await?;
    // 来源的「上次索引时间」随每次导入推进；只影响新鲜度展示。
    let _ = sqlx::query("UPDATE kb_source SET indexed_at = ? WHERE id = ?")
        .bind(unix_now())
        .bind(request.source_id)
        .execute(store.pool())
        .await;
    tracing::info!(
        source_id = request.source_id,
        path = request.path,
        chunks = summary.chunks,
        symbols = summary.symbols,
        "文档导入完成"
    );
    Ok(summary)
}

/// 单文档解析后的入库事务：删旧 → 插文档 → 插切片 → 插符号。
async fn store_parsed_document(
    store: &KnowledgeStore,
    request: &ImportRequest<'_>,
    parsed: &ParsedDocument,
    bytes: &[u8],
    metadata: &std::fs::Metadata,
) -> Result<ImportSummary, KnowledgeError> {
    let document_id = uuid::Uuid::new_v4().to_string();
    let content_hash = sha256_hex(bytes);
    let mtime = metadata
        .modified()
        .ok()
        .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
        .map(|value| value.as_secs() as i64)
        .unwrap_or_else(unix_now);

    let mut tx = store.pool().begin().await?;
    sqlx::query("DELETE FROM kb_document WHERE source_id = ? AND path = ?")
        .bind(request.source_id)
        .bind(request.path)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO kb_document \
         (id, source_id, path, lang, content_hash, mtime, bytes, title) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&document_id)
    .bind(request.source_id)
    .bind(request.path)
    .bind(request.format.as_str())
    .bind(&content_hash)
    .bind(mtime)
    .bind(bytes.len() as i64)
    .bind(&parsed.title)
    .execute(&mut *tx)
    .await?;

    for (ordinal, segment) in parsed.segments.iter().enumerate() {
        let tokens = segment.text.chars().count().div_ceil(KNOWLEDGE_TOKEN_CHARS_PER_TOKEN).max(1);
        sqlx::query(
            "INSERT INTO kb_chunk \
             (id, document_id, ordinal, kind, symbol, start_line, end_line, text, tokens) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(&document_id)
        .bind(ordinal as i64)
        .bind(segment.kind.as_str())
        .bind(segment.symbol.as_deref())
        .bind(segment.start_line as i64)
        .bind(segment.end_line as i64)
        .bind(&segment.text)
        .bind(tokens as i64)
        .execute(&mut *tx)
        .await?;
    }
    for symbol in &parsed.symbols {
        sqlx::query(
            "INSERT INTO kb_symbol (id, document_id, name, kind, start_line, end_line) \
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(&document_id)
        .bind(&symbol.name)
        .bind(symbol.kind.as_str())
        .bind(symbol.start_line as i64)
        .bind(symbol.end_line as i64)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;

    Ok(ImportSummary {
        document_id: Some(document_id),
        title: parsed.title.clone(),
        chunks: parsed.segments.len(),
        symbols: parsed.symbols.len(),
        quarantined: 0,
        imported: true,
    })
}

/// 建来源（若不存在）并回写 `local_only`，返回来源的 `max_bytes`。
async fn register_source(
    pool: &SqlitePool,
    source_id: &str,
    local_only: bool,
    kind: &str,
) -> Result<u64, KnowledgeError> {
    sqlx::query(
        "INSERT INTO kb_source (id, kind, root, revision, indexed_at, status, local_only) \
         VALUES (?, ?, NULL, NULL, ?, ?, ?) \
         ON CONFLICT(id) DO UPDATE SET local_only = excluded.local_only",
    )
    .bind(source_id)
    .bind(kind)
    .bind(unix_now())
    .bind(KNOWLEDGE_STATUS_READY)
    .bind(i64::from(local_only))
    .execute(pool)
    .await?;
    let max_bytes: i64 = sqlx::query_scalar("SELECT max_bytes FROM kb_source WHERE id = ?")
        .bind(source_id)
        .fetch_one(pool)
        .await?;
    Ok(max_bytes.max(0) as u64)
}

/// 命中敏感规则的文档：删掉旧版本，把命中写进隔离队列。
async fn quarantine_document(
    store: &KnowledgeStore,
    request: &ImportRequest<'_>,
    findings: &[SensitiveFinding],
) -> Result<usize, KnowledgeError> {
    let at = unix_now();
    let mut tx = store.pool().begin().await?;
    sqlx::query("DELETE FROM kb_document WHERE source_id = ? AND path = ?")
        .bind(request.source_id)
        .bind(request.path)
        .execute(&mut *tx)
        .await?;
    for finding in findings {
        sqlx::query(
            "INSERT INTO kb_import_quarantine (source_id, path, rule, excerpt, at, status) \
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(request.source_id)
        .bind(request.path)
        .bind(finding.rule)
        .bind(&finding.excerpt)
        .bind(at)
        .bind(QUARANTINE_STATUS_PENDING)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(findings.len())
}

/// 一条敏感命中；`excerpt` 已掩码，不含原始秘密。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SensitiveFinding {
    /// 规则标识。
    pub(crate) rule: &'static str,
    /// 掩码后的片段。
    pub(crate) excerpt: String,
}

/// 逐行扫描敏感信息；命中数封顶 [`SENSITIVE_MAX_FINDINGS`]。
fn scan_sensitive(text: &str) -> Vec<SensitiveFinding> {
    let mut findings = Vec::new();
    for line in text.lines() {
        if findings.len() >= SENSITIVE_MAX_FINDINGS {
            break;
        }
        if let Some(finding) = private_key_finding(line) {
            findings.push(finding);
        }
        if let Some(finding) = aws_key_finding(line) {
            findings.push(finding);
        }
        if let Some(finding) = credential_finding(line) {
            findings.push(finding);
        }
    }
    findings.truncate(SENSITIVE_MAX_FINDINGS);
    findings
}

/// 识别 `-----BEGIN ... PRIVATE KEY-----` 文件头。
fn private_key_finding(line: &str) -> Option<SensitiveFinding> {
    if !line.contains(PRIVATE_KEY_BEGIN) {
        return None;
    }
    if !line.to_ascii_uppercase().contains(PRIVATE_KEY_MARKER) {
        return None;
    }
    Some(SensitiveFinding {
        rule: SENSITIVE_RULE_PRIVATE_KEY,
        excerpt: format!("{PRIVATE_KEY_BEGIN} … {PRIVATE_KEY_MARKER}"),
    })
}

/// 识别 AWS 访问密钥：`AKIA` + 16 位大写字母或数字。
fn aws_key_finding(line: &str) -> Option<SensitiveFinding> {
    let bytes = line.as_bytes();
    let total = AWS_ACCESS_KEY_PREFIX_CHARS + AWS_ACCESS_KEY_SUFFIX_CHARS;
    let mut cursor = 0usize;
    while let Some(offset) = line[cursor..].find("AKIA") {
        let start = cursor + offset;
        let end = start + total;
        if end <= bytes.len()
            && bytes[start + AWS_ACCESS_KEY_PREFIX_CHARS..end]
                .iter()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
        {
            let masked = format!("{}***", &line[start..start + AWS_ACCESS_KEY_PREFIX_CHARS]);
            return Some(SensitiveFinding { rule: SENSITIVE_RULE_AWS_KEY, excerpt: masked });
        }
        cursor = start + 1;
    }
    None
}

/// 识别 `password=` / `token=` / `secret=` / `passwd=` 形式的赋值。
fn credential_finding(line: &str) -> Option<SensitiveFinding> {
    let lowered = line.to_ascii_lowercase();
    for key in CREDENTIAL_KEYS {
        let mut cursor = 0usize;
        while let Some(offset) = lowered[cursor..].find(key) {
            let key_start = cursor + offset;
            let after_key = key_start + key.len();
            if let Some(excerpt) = credential_value(&lowered[after_key..], key) {
                return Some(SensitiveFinding { rule: SENSITIVE_RULE_CREDENTIAL, excerpt });
            }
            cursor = after_key;
        }
    }
    None
}

/// 从键名之后的部分确认是否存在 `= 值`；有则返回掩码片段。
fn credential_value(rest: &str, key: &str) -> Option<String> {
    let trimmed = rest.trim_start();
    let assignment = trimmed.strip_prefix('=')?;
    let mut chars = assignment.trim_start().chars();
    let mut significant = 0usize;
    let mut saw_value = false;
    for ch in chars.by_ref() {
        // 值两侧允许成对引号；引号本身不计入有效字符。
        if ch == '"' || ch == '\'' {
            continue;
        }
        if ch.is_whitespace() || matches!(ch, '&' | ';' | ',' | ')' | '}') {
            break;
        }
        saw_value = true;
        significant += 1;
        if significant >= CREDENTIAL_MIN_VALUE_CHARS {
            return Some(format!("{key}=***"));
        }
    }
    let _ = saw_value;
    None
}

/// 敏感扫描的独立入口；验收与后续管理接口共用。
pub fn scan_for_secrets(text: &str) -> Vec<(String, String)> {
    scan_sensitive(text)
        .into_iter()
        .map(|finding| (finding.rule.to_string(), finding.excerpt))
        .collect()
}

/// 读取一个来源的隔离队列。
pub async fn list_quarantine(
    pool: &SqlitePool,
    source_id: &str,
) -> Result<Vec<QuarantineEntry>, KnowledgeError> {
    let rows: Vec<(i64, String, String, String, i64, String)> = sqlx::query_as(
        "SELECT id, path, rule, excerpt, at, status FROM kb_import_quarantine \
         WHERE source_id = ? ORDER BY id",
    )
    .bind(source_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, path, rule, excerpt, at, status)| QuarantineEntry {
            id,
            path,
            rule,
            excerpt,
            at,
            status,
        })
        .collect())
}

/// 人工确认放行：只改状态，不自动入库；复核后重新调 [`import_document`] 才会进正式索引。
pub async fn release_quarantined(store: &KnowledgeStore, id: i64) -> Result<bool, KnowledgeError> {
    let result =
        sqlx::query("UPDATE kb_import_quarantine SET status = ? WHERE id = ? AND status = ?")
            .bind(QUARANTINE_STATUS_RELEASED)
            .bind(id)
            .bind(QUARANTINE_STATUS_PENDING)
            .execute(store.pool())
            .await?;
    tracing::info!(id, released = result.rows_affected() > 0, "隔离条目放行");
    Ok(result.rows_affected() > 0)
}

/// 丢弃一条隔离记录（确认里面没有需要保留的线索时用）。
pub async fn drop_quarantined(store: &KnowledgeStore, id: i64) -> Result<bool, KnowledgeError> {
    let result = sqlx::query("DELETE FROM kb_import_quarantine WHERE id = ?")
        .bind(id)
        .execute(store.pool())
        .await?;
    Ok(result.rows_affected() > 0)
}

/// 拼一条引用串：`[kb:<来源名>/<文档路径>#<切片序号>]`。
pub fn citation(kb_name: &str, document_path: &str, ordinal: i64) -> String {
    format!(
        "{CITATION_PREFIX}{kb_name}{CITATION_PATH_SEPARATOR}{document_path}\
         {CITATION_ORDINAL_SEPARATOR}{ordinal}{CITATION_SUFFIX}"
    )
}

/// 按引用串回查原文位置；文档或切片不存在时返回 `None`。
pub async fn resolve_citation(
    pool: &SqlitePool,
    kb_name: &str,
    document_path: &str,
    ordinal: i64,
) -> Result<Option<CitationTarget>, KnowledgeError> {
    let row: Option<(Option<i64>, Option<i64>, String)> = sqlx::query_as(
        "SELECT c.start_line, c.end_line, c.text FROM kb_chunk c \
         JOIN kb_document d ON d.id = c.document_id \
         WHERE d.source_id = ? AND d.path = ? AND c.ordinal = ? LIMIT 1",
    )
    .bind(kb_name)
    .bind(document_path)
    .bind(ordinal)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|(start_line, end_line, text)| CitationTarget {
        start_line: start_line.unwrap_or(0).max(0) as usize,
        end_line: end_line.unwrap_or(0).max(0) as usize,
        text,
    }))
}

/// 最小检索：标题面包屑模糊匹配优先，其次正文 `LIKE`。
///
/// 完整 RRF 混合排序属于 `.36`；这里只保证「导入后能查得到」，供验收与
/// 早起的调用方使用。
pub async fn search_documents(
    pool: &SqlitePool,
    source_id: &str,
    term: &str,
    limit: usize,
) -> Result<Vec<SearchHit>, KnowledgeError> {
    let pattern = format!("%{term}%");
    let effective_limit = if limit == 0 { KNOWLEDGE_SEARCH_DEFAULT_LIMIT } else { limit };
    let rows: Vec<(String, i64, String, Option<String>, i64, i64, String)> = sqlx::query_as(
        "SELECT d.path, c.ordinal, c.kind, c.symbol, \
                COALESCE(c.start_line, 0), COALESCE(c.end_line, 0), c.text \
         FROM kb_chunk c JOIN kb_document d ON d.id = c.document_id \
         WHERE d.source_id = ? AND (c.symbol LIKE ? OR c.text LIKE ?) \
         ORDER BY CASE WHEN c.symbol LIKE ? THEN 0 ELSE 1 END, \
                  length(d.path), d.path, c.ordinal \
         LIMIT ?",
    )
    .bind(source_id)
    .bind(&pattern)
    .bind(&pattern)
    .bind(&pattern)
    .bind(effective_limit as i64)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(path, ordinal, kind, symbol, start_line, end_line, text)| {
            let matched = if symbol.as_deref().map(|value| value.contains(term)).unwrap_or(false) {
                SearchMatch::Symbol
            } else {
                SearchMatch::Text
            };
            SearchHit {
                path,
                ordinal,
                kind,
                symbol,
                start_line: start_line.max(0) as usize,
                end_line: end_line.max(0) as usize,
                text,
                matched,
            }
        })
        .collect())
}

/// 按路径删除文档；必须显式二次确认。
///
/// 删除文档会级联清掉切片、符号、向量与 FTS 行（外键 + 触发器）。
pub async fn delete_document(
    store: &KnowledgeStore,
    source_id: &str,
    document_path: &str,
    confirmed: bool,
) -> Result<u64, KnowledgeError> {
    if !confirmed {
        return Err(KnowledgeError::Policy(format!(
            "删除 {document_path} 会清掉该文档全部切片与向量，需二次确认（confirmed = true）"
        )));
    }
    let result = sqlx::query("DELETE FROM kb_document WHERE source_id = ? AND path = ?")
        .bind(source_id)
        .bind(document_path)
        .execute(store.pool())
        .await?;
    tracing::info!(
        source_id,
        path = document_path,
        deleted = result.rows_affected(),
        "文档及其切片已删除"
    );
    Ok(result.rows_affected())
}

/// 出境闸：返回可发给远程模型的切片。
///
/// `local_only = 1` 的来源一律把正文换成
/// [`KNOWLEDGE_LOCAL_ONLY_PLACEHOLDER`]；来源不存在时按最严处理（同样脱敏），
/// 避免拼错来源名反而把正文漏出去。
pub async fn export_chunks_for_remote(
    pool: &SqlitePool,
    source_id: &str,
    limit: usize,
) -> Result<Vec<RemoteChunk>, KnowledgeError> {
    let flag: Option<i64> = sqlx::query_scalar("SELECT local_only FROM kb_source WHERE id = ?")
        .bind(source_id)
        .fetch_optional(pool)
        .await?;
    let redacted = flag.unwrap_or(1) != 0;
    let effective_limit = if limit == 0 { KNOWLEDGE_SEARCH_DEFAULT_LIMIT } else { limit };
    let rows: Vec<(String, i64, String)> = sqlx::query_as(
        "SELECT d.path, c.ordinal, c.text FROM kb_chunk c \
         JOIN kb_document d ON d.id = c.document_id \
         WHERE d.source_id = ? ORDER BY d.path, c.ordinal LIMIT ?",
    )
    .bind(source_id)
    .bind(effective_limit as i64)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(path, ordinal, text)| RemoteChunk {
            path,
            ordinal,
            text: if redacted { KNOWLEDGE_LOCAL_ONLY_PLACEHOLDER.to_string() } else { text },
            redacted,
        })
        .collect())
}

/// 取文件名（不含扩展名）作标题兜底。
fn file_stem(path: &str) -> String {
    Path::new(path).file_stem().and_then(|value| value.to_str()).unwrap_or(path).to_string()
}
