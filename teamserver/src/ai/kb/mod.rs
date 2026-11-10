//! 知识库（M5）：独立 SQLite 文件的索引与检索。
//!
//! 与团队库（`ts_*` 表）物理隔离：知识库落在 `knowledge.db`，只存代码/文档
//! 切片，不存会话、审计和凭据。模块划分：
//! - [`schema`]：表结构与版本迁移（`PRAGMA user_version`）；
//! - [`store`]：文件路径解析、连接池打开、权限收紧；
//! - [`index`]：扫描、增量判定、切片与入库；
//! - [`map`]：repo map 渲染与 token 预算截断；
//! - [`status`]：新鲜度与失败清单的只读视图；
//! - [`search`]：关键词 / 符号 / 向量三路召回与 RRF 融合检索。
//! - [`remote`]：目标主机文件元数据索引（默认关闭，只记元数据不拉内容）。
//!
//! 设计依据：`docs/AI-KNOWLEDGE-PLAN.md` §4-§5 与 §10。

pub mod import;
pub mod index;
pub mod map;
pub mod remote;
pub mod remote_store;
pub mod schema;
pub mod search;
pub mod status;
pub mod store;
pub mod symbols;

/// 文档导入的公开出口；对外只暴露一次，避免调用方跨模块拼路径。
pub use import::{
    CITATION_PREFIX, CitationTarget, ImportFormat, ImportRequest, ImportSummary,
    KNOWLEDGE_CHUNK_KIND_DOC, KNOWLEDGE_CHUNK_KIND_TABLE, KNOWLEDGE_IMPORT_MAX_FILE_BYTES,
    KNOWLEDGE_LOCAL_ONLY_PLACEHOLDER, KNOWLEDGE_SEARCH_DEFAULT_LIMIT, KNOWLEDGE_SOURCE_KIND_DOC,
    QUARANTINE_STATUS_PENDING, QUARANTINE_STATUS_RELEASED, QuarantineEntry, RemoteChunk,
    SENSITIVE_MAX_FINDINGS, SearchHit, SearchMatch, citation, delete_document, drop_quarantined,
    export_chunks_for_remote, import_document, list_quarantine, release_quarantined,
    resolve_citation, scan_for_secrets, search_documents,
};
pub use index::{
    ChangeKind, FileChange, IgnoreRules, IndexFailure, IndexSummary, ScanPlan, SkippedEntry,
    index_source, load_gitignore, scan_source,
};
pub use map::{
    MapEntry, REPO_MAP_DEFAULT_TOKENS, REPO_MAP_MAX_SYMBOLS_PER_FILE, RepoMap, build_repo_map,
    render_repo_map,
};
pub use remote::{
    REMOTE_AUDIT_ACTION_ENABLED, REMOTE_AUDIT_TARGET_KIND, REMOTE_INDEX_DEFAULT_ENABLED,
    REMOTE_MAX_ENTRIES, REMOTE_NAMESPACE_PREFIX, REMOTE_SOURCE_KIND, RemoteEntry,
    RemoteIndexConfig, RemoteScanPlan, parse_listing, path_depth, plan_remote_changes,
    record_remote_index_enabled, remote_agent_id, remote_namespace,
};
pub use remote_store::{REMOTE_REVISION_INCOMPLETE, RemoteStoreSummary, store_remote_listing};
pub use schema::{AppliedSchema, KNOWLEDGE_SCHEMA_VERSION, KnowledgeError};
pub use search::{
    DEFAULT_TOP_K, KnowledgeSearchRequest, KnowledgeSearchResponse, MAX_RESULT_TOKENS, MAX_TOP_K,
    SearchFilters, SearchResultItem, embed_text, search, store_embeddings,
};
pub use status::{FailureView, KnowledgeStatus, knowledge_status};
pub use store::{KnowledgeStore, default_database_path};
pub use symbols::{Symbol, SymbolKind, enclosing_symbol, extract_symbols};
