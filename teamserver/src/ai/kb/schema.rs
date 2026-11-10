//! 知识库（M5）SQLite 结构与版本迁移。
//!
//! 为什么单独一套迁移：知识库落在自己的 `knowledge.db` 文件里，与团队库
//! （`ts_*` 表）物理隔离。这样删库重建、单独备份、按需丢弃索引都不会碰到
//! 会话、审计与凭据数据。版本号写在 SQLite 内建的 `PRAGMA user_version`，
//! 每个版本在事务里执行；任一语句失败整版回滚，旧索引原样保留。
//! `down` 脚本用于整体退回（例如 schema 升级后发现不兼容）。
//!
//! 设计依据：`docs/AI-KNOWLEDGE-PLAN.md` §4.1（表结构）、§10（新鲜度）、
//! §11（隐私：索引库被其他用户读取 → 目录 ACL 收紧、文件 0600）。
//!
//! 与文档的已知差异：额外增加 `kb_index_failure` 表。文档只写了“失败清单
//! 由 knowledge_status 返回”，但清单需要跨重启保留，因此必须落库；该表只
//! 存路径、阶段、错误文本与时间，不存文件内容。

use std::collections::BTreeSet;

use sqlx::SqlitePool;

/// 当前知识库 schema 版本；新增一条 [`MIGRATIONS`] 时同步加一。
pub const KNOWLEDGE_SCHEMA_VERSION: i64 = 2;

/// 单个版本的迁移定义。
///
/// 字段全部为编译期常量，运行期只读；`up` 与 `down` 都是可包含多条语句的
/// SQL 脚本，交给 `sqlx::raw_sql` 逐句执行。
#[derive(Debug, Clone, Copy)]
pub struct Migration {
    /// 版本号；必须严格递增，且与写入 `PRAGMA user_version` 的值一致。
    pub version: i64,
    /// 版本短名；只用于日志与排错，允许重命名但不允许重复。
    pub name: &'static str,
    /// 升级脚本；在事务内执行。
    pub up: &'static str,
    /// 回退脚本；必须在升级脚本之后仍能成功执行。
    pub down: &'static str,
}

/// v1：知识库六张表 + 失败清单 + FTS5 全文索引。
///
/// 外键全部带 `ON DELETE CASCADE`：删来源即删文档，删文档即删切片、符号与
/// 向量，避免增量索引留下孤儿行。FTS5 用外部内容表（`content='kb_chunk'`），
/// 正文不重复存储；增删改由三个触发器同步，删除必须走 `'delete'` 指令，
/// 否则 FTS 索引会残留旧词。
const V1_UP: &str = r#"
CREATE TABLE kb_source (
  id          TEXT PRIMARY KEY,
  kind        TEXT NOT NULL,
  root        TEXT,
  revision    TEXT,
  indexed_at  INTEGER NOT NULL DEFAULT 0,
  status      TEXT NOT NULL
);

CREATE TABLE kb_document (
  id           TEXT PRIMARY KEY,
  source_id    TEXT NOT NULL REFERENCES kb_source(id) ON DELETE CASCADE,
  path         TEXT NOT NULL,
  lang         TEXT,
  content_hash TEXT NOT NULL,
  mtime        INTEGER NOT NULL,
  bytes        INTEGER NOT NULL,
  UNIQUE(source_id, path)
);

CREATE TABLE kb_chunk (
  id          TEXT PRIMARY KEY,
  document_id TEXT NOT NULL REFERENCES kb_document(id) ON DELETE CASCADE,
  ordinal     INTEGER NOT NULL,
  kind        TEXT NOT NULL,
  symbol      TEXT,
  start_line  INTEGER,
  end_line    INTEGER,
  text        TEXT NOT NULL,
  tokens      INTEGER NOT NULL
);

CREATE TABLE kb_symbol (
  id          TEXT PRIMARY KEY,
  document_id TEXT NOT NULL REFERENCES kb_document(id) ON DELETE CASCADE,
  name        TEXT NOT NULL,
  kind        TEXT NOT NULL,
  start_line  INTEGER NOT NULL,
  end_line    INTEGER NOT NULL
);

CREATE TABLE kb_vector (
  chunk_id TEXT NOT NULL REFERENCES kb_chunk(id) ON DELETE CASCADE,
  model    TEXT NOT NULL,
  dim      INTEGER NOT NULL,
  vec      BLOB NOT NULL,
  PRIMARY KEY (chunk_id, model)
);

CREATE TABLE kb_index_failure (
  id        INTEGER PRIMARY KEY AUTOINCREMENT,
  source_id TEXT NOT NULL REFERENCES kb_source(id) ON DELETE CASCADE,
  path      TEXT NOT NULL,
  stage     TEXT NOT NULL,
  message   TEXT NOT NULL,
  at        INTEGER NOT NULL
);

CREATE VIRTUAL TABLE kb_chunk_fts USING fts5(
  text,
  symbol,
  content='kb_chunk',
  content_rowid='rowid',
  tokenize='unicode61'
);

CREATE TRIGGER kb_chunk_ai AFTER INSERT ON kb_chunk BEGIN
  INSERT INTO kb_chunk_fts(rowid, text, symbol) VALUES (new.rowid, new.text, new.symbol);
END;

CREATE TRIGGER kb_chunk_ad AFTER DELETE ON kb_chunk BEGIN
  INSERT INTO kb_chunk_fts(kb_chunk_fts, rowid, text, symbol)
    VALUES ('delete', old.rowid, old.text, old.symbol);
END;

CREATE TRIGGER kb_chunk_au AFTER UPDATE ON kb_chunk BEGIN
  INSERT INTO kb_chunk_fts(kb_chunk_fts, rowid, text, symbol)
    VALUES ('delete', old.rowid, old.text, old.symbol);
  INSERT INTO kb_chunk_fts(rowid, text, symbol) VALUES (new.rowid, new.text, new.symbol);
END;

CREATE INDEX kb_document_source ON kb_document(source_id);
CREATE INDEX kb_chunk_document ON kb_chunk(document_id, ordinal);
CREATE INDEX kb_symbol_document ON kb_symbol(document_id);
CREATE INDEX kb_vector_model ON kb_vector(model);
CREATE INDEX kb_index_failure_source ON kb_index_failure(source_id, at);
"#;

/// v1 的回退：先删触发器与虚拟表，再按依赖从叶子到根删普通表。
const V1_DOWN: &str = r#"
DROP TRIGGER IF EXISTS kb_chunk_au;
DROP TRIGGER IF EXISTS kb_chunk_ad;
DROP TRIGGER IF EXISTS kb_chunk_ai;
DROP TABLE IF EXISTS kb_chunk_fts;
DROP TABLE IF EXISTS kb_vector;
DROP TABLE IF EXISTS kb_symbol;
DROP TABLE IF EXISTS kb_chunk;
DROP TABLE IF EXISTS kb_index_failure;
DROP TABLE IF EXISTS kb_document;
DROP TABLE IF EXISTS kb_source;
"#;

/// v2：文档库策略（仅本地、容量、保留期）+ 文档标题 + 敏感内容隔离队列。
///
/// 为什么加 `title`：按标题层级切片需要把「文档标题 > 一级 > 二级」面包屑
/// 落库；面包屑本身写 `kb_chunk.symbol`，文档级标题写 `kb_document.title`，
/// 这样引用回查不必再读原文件。
/// 为什么隔离队列不带正文：命中敏感规则的内容不应再次落库。队列只存规则名、
/// 掩码后的片段与时间，人工确认后由调用方重新导入原文件。
const V2_UP: &str = r#"
ALTER TABLE kb_source ADD COLUMN local_only INTEGER NOT NULL DEFAULT 0;
ALTER TABLE kb_source ADD COLUMN max_bytes INTEGER NOT NULL DEFAULT 2147483648;
ALTER TABLE kb_source ADD COLUMN retention_days INTEGER NOT NULL DEFAULT 0;
ALTER TABLE kb_document ADD COLUMN title TEXT;

CREATE TABLE kb_import_quarantine (
  id        INTEGER PRIMARY KEY AUTOINCREMENT,
  source_id TEXT NOT NULL REFERENCES kb_source(id) ON DELETE CASCADE,
  path      TEXT NOT NULL,
  rule      TEXT NOT NULL,
  excerpt   TEXT NOT NULL,
  at        INTEGER NOT NULL,
  status    TEXT NOT NULL
);

CREATE INDEX kb_import_quarantine_source ON kb_import_quarantine(source_id, status, at);
"#;

/// v2 的回退：先删索引与队列表，再按新增顺序反向删列。
///
/// `ALTER TABLE ... DROP COLUMN` 要求被删列没有索引、主键或生成列约束；
/// 这里四列都只是普通列，满足条件。
const V2_DOWN: &str = r#"
DROP INDEX IF EXISTS kb_import_quarantine_source;
DROP TABLE IF EXISTS kb_import_quarantine;
ALTER TABLE kb_document DROP COLUMN title;
ALTER TABLE kb_source DROP COLUMN retention_days;
ALTER TABLE kb_source DROP COLUMN max_bytes;
ALTER TABLE kb_source DROP COLUMN local_only;
"#;

/// 全部迁移；顺序即执行顺序，版本号必须严格递增。
pub const MIGRATIONS: &[Migration] = &[
    Migration { version: 1, name: "kb_tables", up: V1_UP, down: V1_DOWN },
    Migration { version: 2, name: "kb_doc_policy", up: V2_UP, down: V2_DOWN },
];

/// 知识库层错误。
///
/// 不实现 `From<KnowledgeError>` 到团队库错误的转换：知识库故障只影响检索，
/// 不应把任何会话或指令数据一起判死。
#[derive(Debug, thiserror::Error)]
pub enum KnowledgeError {
    /// SQLite 驱动层错误（连接、语法、约束）。
    #[error("知识库 SQLite 错误: {0}")]
    Sqlx(#[from] sqlx::Error),
    /// 文件系统错误（建目录、读权限）。
    #[error("知识库文件读写失败: {0}")]
    Io(#[from] std::io::Error),
    /// 结构异常：例如版本号比代码支持的还新。
    #[error("知识库结构异常: {0}")]
    Schema(String),
    /// 策略拒绝：二次确认缺失、容量超限、来源配置非法等「代码本身没坏，
    /// 但按策略不能继续」的情况。与 `Schema` 分开，便于调用方决定是否可重试。
    #[error("知识库策略拒绝: {0}")]
    Policy(String),
}

/// 一次迁移执行的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedSchema {
    /// 执行前的版本号；0 表示空库。
    pub from: i64,
    /// 执行后的版本号。
    pub to: i64,
    /// 本次实际执行过的版本号，升序。
    pub applied: Vec<i64>,
}

/// 读取当前 schema 版本。
pub async fn current_version(pool: &SqlitePool) -> Result<i64, KnowledgeError> {
    let version: i64 = sqlx::query_scalar("PRAGMA user_version").fetch_one(pool).await?;
    Ok(version)
}

/// 把库升级到 [`KNOWLEDGE_SCHEMA_VERSION`]；已是最新时为空操作。
///
/// 幂等：可以每次打开数据库都调用。高于代码支持的版本直接报错，避免旧程序
/// 把新库写坏。
pub async fn apply_migrations(pool: &SqlitePool) -> Result<AppliedSchema, KnowledgeError> {
    let from = current_version(pool).await?;
    if from > KNOWLEDGE_SCHEMA_VERSION {
        return Err(KnowledgeError::Schema(format!(
            "数据库版本 {from} 高于程序支持的 {KNOWLEDGE_SCHEMA_VERSION}；请升级程序后重试"
        )));
    }
    let mut applied = Vec::new();
    for migration in MIGRATIONS.iter().filter(|item| item.version > from) {
        let mut tx = pool.begin().await?;
        sqlx::raw_sql(migration.up).execute(&mut *tx).await?;
        // PRAGMA 不支持参数绑定；版本号来自上面的常量表，不含外部输入。
        let pragma = format!("PRAGMA user_version = {}", migration.version);
        sqlx::raw_sql(&pragma).execute(&mut *tx).await?;
        tx.commit().await?;
        applied.push(migration.version);
    }
    Ok(AppliedSchema { from, to: current_version(pool).await?, applied })
}

/// 回退最后一个已应用的版本；空库返回 `None`。
///
/// 回退同样跑在事务里：脚本中途失败时版本号不变，库保持回退前的样子。
/// 返回回退后的版本号。
pub async fn rollback_last(pool: &SqlitePool) -> Result<Option<i64>, KnowledgeError> {
    let current = current_version(pool).await?;
    let target =
        MIGRATIONS.iter().filter(|item| item.version <= current).max_by_key(|item| item.version);
    let Some(migration) = target else {
        return Ok(None);
    };
    let previous = MIGRATIONS
        .iter()
        .filter(|item| item.version < migration.version)
        .map(|item| item.version)
        .max()
        .unwrap_or(0);
    let mut tx = pool.begin().await?;
    sqlx::raw_sql(migration.down).execute(&mut *tx).await?;
    let pragma = format!("PRAGMA user_version = {previous}");
    sqlx::raw_sql(&pragma).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Some(previous))
}

/// 列出库里的用户表名；排错与测试用。
pub async fn table_names(pool: &SqlitePool) -> Result<BTreeSet<String>, KnowledgeError> {
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type IN ('table', 'view') ORDER BY name",
    )
    .fetch_all(pool)
    .await?;
    Ok(names.into_iter().collect())
}
#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    /// 单连接内存库：`sqlite::memory:` 每个连接是独立数据库，
    /// 必须把池限制为 1，否则后面的语句看不到前面建的表。
    async fn memory_pool() -> SqlitePool {
        SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("内存库")
    }

    /// 迁移幂等 + 回退 + 再升级。
    #[tokio::test]
    async fn migrations_apply_rollback_and_reapply() {
        let pool = memory_pool().await;
        let first = apply_migrations(&pool).await.expect("首次迁移");
        assert_eq!(first.from, 0);
        assert_eq!(first.to, KNOWLEDGE_SCHEMA_VERSION);
        assert_eq!(first.applied, vec![1, 2]);
        let tables = table_names(&pool).await.expect("表名");
        assert!(tables.contains("kb_chunk_fts"));
        assert!(tables.contains("kb_import_quarantine"));

        let second = apply_migrations(&pool).await.expect("重复迁移");
        assert!(second.applied.is_empty(), "已是最新版本时应为空操作");

        // 先退回 v1：v1 的六张表仍在，只是少了 v2 的策略列与隔离队列。
        let rolled_back = rollback_last(&pool).await.expect("回退到 v1");
        assert_eq!(rolled_back, Some(1));
        assert_eq!(current_version(&pool).await.expect("版本"), 1);
        let tables = table_names(&pool).await.expect("表名");
        assert!(tables.contains("kb_source"));
        assert!(!tables.contains("kb_import_quarantine"));

        // 再退回空库。
        let rolled_back = rollback_last(&pool).await.expect("回退到 0");
        assert_eq!(rolled_back, Some(0));
        assert_eq!(current_version(&pool).await.expect("版本"), 0);
        let tables = table_names(&pool).await.expect("表名");
        assert!(!tables.contains("kb_source"));

        let rebuilt = apply_migrations(&pool).await.expect("重建");
        assert_eq!(rebuilt.to, KNOWLEDGE_SCHEMA_VERSION);
    }

    /// 库版本高于程序支持版本时必须拒绝，避免旧程序写坏新库。
    #[tokio::test]
    async fn rejects_database_from_future() {
        let pool = memory_pool().await;
        apply_migrations(&pool).await.expect("迁移");
        sqlx::raw_sql("PRAGMA user_version = 99").execute(&pool).await.expect("改版本");
        let error = apply_migrations(&pool).await.expect_err("应拒绝未来版本");
        assert!(matches!(error, KnowledgeError::Schema(_)));
    }
}
