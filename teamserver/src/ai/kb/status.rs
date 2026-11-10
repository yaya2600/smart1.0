//! 知识库状态的只读视图。
//!
//! 供 UI 与 AI 工具回答三个问题：索引好了没、数据新不新、哪些文件坏了。
//! 状态取值只允许 `idle / indexing / ready / failed`（`docs/AI-KNOWLEDGE-PLAN.md`
//! §4.1），本模块不写任何表。

use sqlx::SqlitePool;

use super::schema::KnowledgeError;

/// 来源已登记但尚未索引过。
pub const KNOWLEDGE_STATUS_IDLE: &str = "idle";
/// 正在索引；检索仍可用，但结果可能缺少最新文件。
pub const KNOWLEDGE_STATUS_INDEXING: &str = "indexing";
/// 索引完成且全部文件成功。
pub const KNOWLEDGE_STATUS_READY: &str = "ready";
/// 索引完成但存在失败文件；成功部分仍可检索。
pub const KNOWLEDGE_STATUS_FAILED: &str = "failed";

/// 失败清单里的一条记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailureView {
    /// 相对路径。
    pub path: String,
    /// 失败阶段：scan / read / decode / store。
    pub stage: String,
    /// 错误文本（不含文件内容）。
    pub message: String,
    /// 记录时间（Unix 秒）。
    pub at: i64,
}

/// 单个来源的状态快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnowledgeStatus {
    /// 来源标识，如 `repo:smartlink`。
    pub source_id: String,
    /// 来源类型：repo / doc / memory / remote-fs。
    pub kind: String,
    /// 索引根目录；纯内存来源为 `None`。
    pub root: Option<String>,
    /// 上次索引时记录的版本号（git commit）。
    pub revision: Option<String>,
    /// 上次索引完成时间（Unix 秒）；0 表示从未索引。
    pub indexed_at: i64,
    /// `idle / indexing / ready / failed` 之一。
    pub status: String,
    /// 调用方给出的当前版本与库里记录不一致时为 true（只提示，不清数据）。
    pub stale: bool,
    /// 是否正在索引；等价于 `status == "indexing"`。
    pub indexing: bool,
    /// 文档数。
    pub documents: i64,
    /// 切片数。
    pub chunks: i64,
    /// 符号数（来自 `kb_symbol`；解析失败的符号不会计入）。
    pub symbols: i64,
    /// 最近一次索引保留的失败清单。
    pub failures: Vec<FailureView>,
}

/// 读取单个来源的状态；来源不存在返回 `None`。
///
/// `current_revision` 由调用方提供（通常是当前 git HEAD）。传 `None` 表示
/// 不判断新鲜度，`stale` 恒为 false。
pub async fn knowledge_status(
    pool: &SqlitePool,
    source_id: &str,
    current_revision: Option<&str>,
) -> Result<Option<KnowledgeStatus>, KnowledgeError> {
    let row: Option<(String, Option<String>, Option<String>, i64, String)> = sqlx::query_as(
        "SELECT kind, root, revision, indexed_at, status FROM kb_source WHERE id = ?",
    )
    .bind(source_id)
    .fetch_optional(pool)
    .await?;
    let Some((kind, root, revision, indexed_at, status)) = row else {
        return Ok(None);
    };
    let documents: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM kb_document WHERE source_id = ?")
        .bind(source_id)
        .fetch_one(pool)
        .await?;
    let chunks: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM kb_chunk WHERE document_id IN (SELECT id FROM kb_document WHERE source_id = ?)",
    )
    .bind(source_id)
    .fetch_one(pool)
    .await?;
    let symbols: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM kb_symbol WHERE document_id IN (SELECT id FROM kb_document WHERE source_id = ?)",
    )
    .bind(source_id)
    .fetch_one(pool)
    .await?;
    let failures: Vec<(String, String, String, i64)> = sqlx::query_as(
        "SELECT path, stage, message, at FROM kb_index_failure WHERE source_id = ? ORDER BY path",
    )
    .bind(source_id)
    .fetch_all(pool)
    .await?;
    let stale = match current_revision {
        Some(current) => revision.as_deref() != Some(current),
        None => false,
    };
    Ok(Some(KnowledgeStatus {
        source_id: source_id.to_string(),
        kind,
        root,
        revision,
        indexed_at,
        indexing: status == KNOWLEDGE_STATUS_INDEXING,
        status,
        stale,
        documents,
        chunks,
        symbols,
        failures: failures
            .into_iter()
            .map(|(path, stage, message, at)| FailureView { path, stage, message, at })
            .collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::kb::store::KnowledgeStore;

    /// 建库并写入一条来源、一条文档、一条切片与一条失败。
    async fn seeded_store() -> (KnowledgeStore, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("临时目录");
        let store =
            KnowledgeStore::open(dir.path().join("knowledge.db")).await.expect("打开知识库");
        let pool = store.pool();
        sqlx::query(
            "INSERT INTO kb_source (id, kind, root, revision, indexed_at, status) VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind("repo:demo")
        .bind("repo")
        .bind("/tmp/demo")
        .bind("abc123")
        .bind(1700000000_i64)
        .bind(KNOWLEDGE_STATUS_FAILED)
        .execute(pool)
        .await
        .expect("写来源");
        sqlx::query(
            "INSERT INTO kb_document (id, source_id, path, lang, content_hash, mtime, bytes) VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind("doc-1")
        .bind("repo:demo")
        .bind("src/lib.rs")
        .bind("rust")
        .bind("hash")
        .bind(1700000000_i64)
        .bind(10_i64)
        .execute(pool)
        .await
        .expect("写文档");
        sqlx::query(
            "INSERT INTO kb_chunk (id, document_id, ordinal, kind, symbol, start_line, end_line, text, tokens) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind("chunk-1")
        .bind("doc-1")
        .bind(0_i64)
        .bind("window")
        .bind(Option::<String>::None)
        .bind(1_i64)
        .bind(3_i64)
        .bind("fn demo() {}")
        .bind(3_i64)
        .execute(pool)
        .await
        .expect("写切片");
        sqlx::query(
            "INSERT INTO kb_index_failure (source_id, path, stage, message, at) VALUES (?, ?, ?, ?, ?)",
        )
        .bind("repo:demo")
        .bind("src/broken.rs")
        .bind("read")
        .bind("拒绝访问")
        .bind(1700000001_i64)
        .execute(pool)
        .await
        .expect("写失败");
        (store, dir)
    }

    /// 计数、状态与失败清单都应读回。
    #[tokio::test]
    async fn status_reports_counts_and_failures() {
        let (store, _dir) = seeded_store().await;
        let status = knowledge_status(store.pool(), "repo:demo", Some("abc123"))
            .await
            .expect("读状态")
            .expect("来源存在");
        assert_eq!(status.documents, 1);
        assert_eq!(status.chunks, 1);
        assert_eq!(status.symbols, 0);
        assert_eq!(status.status, KNOWLEDGE_STATUS_FAILED);
        assert!(!status.indexing);
        assert!(!status.stale);
        assert_eq!(status.failures.len(), 1);
        assert_eq!(status.failures[0].path, "src/broken.rs");
    }

    /// 版本号变化 → stale；来源不存在 → None。
    #[tokio::test]
    async fn status_detects_stale_and_missing() {
        let (store, _dir) = seeded_store().await;
        let stale = knowledge_status(store.pool(), "repo:demo", Some("def456"))
            .await
            .expect("读状态")
            .expect("来源存在");
        assert!(stale.stale);
        let unknown = knowledge_status(store.pool(), "repo:missing", None).await.expect("读状态");
        assert!(unknown.is_none());
    }
}
