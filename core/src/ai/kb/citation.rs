//! 知识库引用串（M5）：拼串与回查。
//!
//! 引用串形如 `[kb:<来源名>/<文档路径>#<切片序号>]`，可直接贴进 AI 回复，
//! 由 [`resolve_citation`] 回查切片正文与行号。这里只依赖 `kb_chunk` /
//! `kb_document` 两张表，不绑定任何文档解析器。

use sqlx::SqlitePool;

use super::schema::KnowledgeError;

/// 引用串前缀。
pub const CITATION_PREFIX: &str = "[kb:";
/// 引用串后缀。
const CITATION_SUFFIX: &str = "]";
/// 引用串中「文档路径」与「切片序号」的分隔符。
const CITATION_ORDINAL_SEPARATOR: char = '#';
/// 引用串中来源名与文档路径的分隔符。
const CITATION_PATH_SEPARATOR: char = '/';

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
