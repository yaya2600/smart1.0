//! 知识库文档导入验收（bead `red-cell-c2-wtn5s.34`）：三格式导入、检索、
//! 引用回链、仅本地出境闸、敏感隔离与删除清理，一次跑完。
//!
//! 用法：
//! ```text
//! cargo run -p red-cell --example kb_doc_acceptance
//! ```
//! 产物落在 `<仓库根>/.artifacts/kb-doc-acceptance/`，每次运行前重建数据库与
//! 三份固定样本，保证统计口径稳定。

use std::path::{Path, PathBuf};

use red_cell::ai::kb::{
    CITATION_PREFIX, CitationTarget, ImportFormat, ImportRequest, ImportSummary,
    KNOWLEDGE_LOCAL_ONLY_PLACEHOLDER, KnowledgeError, KnowledgeStore, QUARANTINE_STATUS_PENDING,
    QUARANTINE_STATUS_RELEASED, citation, delete_document, drop_quarantined,
    export_chunks_for_remote, import_document, list_quarantine, release_quarantined,
    resolve_citation, search_documents,
};
use sqlx::SqlitePool;

/// 正常来源标识：三份格式样本 + 一份敏感样本。
const SOURCE_DOCS: &str = "docs:acceptance";
/// 仅本地来源标识。
const SOURCE_LOCAL: &str = "docs:acceptance-local";
/// Markdown 正文里的唯一词。
const TERM_MARKDOWN: &str = "zzdocmdalpha";
/// Markdown 表格里的唯一词。
const TERM_MD_TABLE: &str = "zzdocmdtable";
/// 纯文本里的唯一词。
const TERM_TEXT: &str = "zzdoctxtline";
/// HTML 正文里的唯一词。
const TERM_HTML: &str = "zzdochtmlalpha";
/// HTML 表格里的唯一词。
const TERM_HTML_TABLE: &str = "zzdochtmltable";
/// 仅本地来源里的唯一词；出境结果不得出现。
const TERM_LOCAL: &str = "zzdoclocalalpha";
/// 敏感样本里的唯一词；被隔离后检索不到。
const TERM_SECRET: &str = "zzdocsecretalpha";
/// AWS 测试密钥的 16 位后缀；仅用于验收，不是真实凭据。
const AWS_TEST_SUFFIX: &str = "ABCDEFGHIJKLMNOP";
/// 凭据测试值；仅用于验收。
const CREDENTIAL_TEST_VALUE: &str = "Sup3rSecretValue";

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".."));
    let root = root.canonicalize()?;
    let base = root.join(".artifacts").join("kb-doc-acceptance");
    let fixtures = base.join("fixtures");
    std::fs::create_dir_all(&fixtures)?;
    write_fixtures(&fixtures)?;
    let store = open_fresh_store(&base).await?;
    println!("验收库: {}", store.path().display());
    let mut passed = true;

    // ---- AC1：三格式各导入一次，切片与标题符号都落库 ----
    let markdown = import_file(&store, SOURCE_DOCS, "handbook.md", false).await?;
    let text = import_file(&store, SOURCE_DOCS, "notes.txt", false).await?;
    let html = import_file(&store, SOURCE_DOCS, "guide.html", false).await?;
    println!(
        "导入: markdown 切片 {} / 符号 {} / 标题「{}」",
        markdown.chunks, markdown.symbols, markdown.title
    );
    println!("导入: text 切片 {} / 符号 {} / 标题「{}」", text.chunks, text.symbols, text.title);
    println!("导入: html 切片 {} / 符号 {} / 标题「{}」", html.chunks, html.symbols, html.title);
    check(
        markdown.imported
            && markdown.document_id.is_some()
            && markdown.chunks > 0
            && markdown.symbols >= 3,
        "AC1 Markdown 导入（切片 + 标题符号）",
        &mut passed,
    );
    check(
        text.imported && text.document_id.is_some() && text.chunks > 0 && text.symbols == 0,
        "AC1 纯文本导入（无标题结构）",
        &mut passed,
    );
    check(
        html.imported && html.document_id.is_some() && html.chunks > 0 && html.symbols >= 2,
        "AC1 HTML 导入（<title> + h1/h2）",
        &mut passed,
    );

    // ---- AC1：正文检索与表格切片 ----
    let markdown_hits = search_documents(store.pool(), SOURCE_DOCS, TERM_MARKDOWN, 0).await?;
    let markdown_hit = markdown_hits.first().cloned();
    check(
        markdown_hit
            .as_ref()
            .map(|hit| hit.path == "handbook.md" && hit.start_line > 0)
            .unwrap_or(false),
        "AC1 Markdown 正文检索命中",
        &mut passed,
    );

    let symbol_hits = search_documents(store.pool(), SOURCE_DOCS, "命令表", 0).await?;
    check(
        symbol_hits
            .first()
            .map(|hit| {
                hit.path == "handbook.md" && hit.symbol.as_deref().unwrap_or("").contains("命令表")
            })
            .unwrap_or(false),
        "AC1 标题面包屑检索命中",
        &mut passed,
    );

    let table_hits = search_documents(store.pool(), SOURCE_DOCS, TERM_MD_TABLE, 0).await?;
    check(
        table_hits.first().map(|hit| hit.kind.as_str() == "table").unwrap_or(false),
        "AC1 Markdown 表格整片入库",
        &mut passed,
    );

    let text_hits = search_documents(store.pool(), SOURCE_DOCS, TERM_TEXT, 0).await?;
    let text_hit = text_hits.first().cloned();
    check(
        text_hit.as_ref().map(|hit| hit.path == "notes.txt").unwrap_or(false),
        "AC1 纯文本检索命中",
        &mut passed,
    );

    let html_hits = search_documents(store.pool(), SOURCE_DOCS, TERM_HTML, 0).await?;
    check(
        html_hits.first().map(|hit| hit.path == "guide.html").unwrap_or(false),
        "AC1 HTML 正文检索命中",
        &mut passed,
    );

    let html_table_hits = search_documents(store.pool(), SOURCE_DOCS, TERM_HTML_TABLE, 0).await?;
    check(
        html_table_hits.first().map(|hit| hit.kind.as_str() == "table").unwrap_or(false),
        "AC1 HTML 表格整片入库",
        &mut passed,
    );

    // ---- AC1：kb_symbol 精确命中标题名 ----
    let heading_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM kb_symbol s JOIN kb_document d ON d.id = s.document_id \
         WHERE d.source_id = ? AND s.name = ? AND s.kind = ?",
    )
    .bind(SOURCE_DOCS)
    .bind("安装")
    .bind("heading")
    .fetch_one(store.pool())
    .await?;
    check(heading_rows >= 2, "AC1 kb_symbol 精确命中「安装」（Markdown + HTML）", &mut passed);

    // ---- AC2：引用串可回原文行号 ----
    let markdown_target = match markdown_hit.as_ref() {
        Some(hit) => resolve_hit(store.pool(), &hit.path, hit.ordinal, hit.text.as_str()).await?,
        None => None,
    };
    check(
        markdown_target
            .as_ref()
            .map(|target| slice_matches(&fixtures.join("handbook.md"), target))
            .transpose()?
            .unwrap_or(false),
        "AC2 Markdown 引用回链到原文行区间",
        &mut passed,
    );
    let text_target = match text_hit.as_ref() {
        Some(hit) => resolve_hit(store.pool(), &hit.path, hit.ordinal, hit.text.as_str()).await?,
        None => None,
    };
    check(
        text_target
            .as_ref()
            .map(|target| slice_matches(&fixtures.join("notes.txt"), target))
            .transpose()?
            .unwrap_or(false),
        "AC2 纯文本引用回链到原文行区间",
        &mut passed,
    );
    if let Some(hit) = markdown_hit.as_ref() {
        let rendered = citation(SOURCE_DOCS, &hit.path, hit.ordinal);
        println!("引用串: {rendered}");
        check(
            rendered.starts_with(CITATION_PREFIX) && rendered.ends_with(']'),
            "AC2 引用串格式稳定",
            &mut passed,
        );
    }

    // ---- AC3：仅本地来源的正文不出境 ----
    let local = import_file(&store, SOURCE_LOCAL, "local.md", true).await?;
    check(local.imported && local.chunks > 0, "AC3 仅本地文档仍可入库", &mut passed);
    let local_hits = search_documents(store.pool(), SOURCE_LOCAL, TERM_LOCAL, 0).await?;
    check(!local_hits.is_empty(), "AC3 仅本地文档在本地可检索", &mut passed);
    let remote = export_chunks_for_remote(store.pool(), SOURCE_LOCAL, 0).await?;
    println!("出境: {} 片，全部脱敏 {}", remote.len(), remote.iter().all(|item| item.redacted));
    check(
        !remote.is_empty()
            && remote
                .iter()
                .all(|item| item.redacted && item.text == KNOWLEDGE_LOCAL_ONLY_PLACEHOLDER),
        "AC3 出境正文替换为占位符",
        &mut passed,
    );
    check(
        !remote.iter().any(|item| item.text.contains(TERM_LOCAL)),
        "AC3 出境结果不含原文关键词",
        &mut passed,
    );

    // ---- 敏感信息：整篇隔离，正文不入库 ----
    let secret = import_file(&store, SOURCE_DOCS, "secret.md", false).await?;
    check(
        !secret.imported && secret.document_id.is_none() && secret.quarantined >= 3,
        "敏感文档整篇隔离（AWS 密钥 + 私钥块 + 凭据赋值）",
        &mut passed,
    );
    let secret_hits = search_documents(store.pool(), SOURCE_DOCS, TERM_SECRET, 0).await?;
    check(secret_hits.is_empty(), "被隔离正文检索不到", &mut passed);
    let queue = list_quarantine(store.pool(), SOURCE_DOCS).await?;
    println!("隔离队列: {} 条", queue.len());
    for entry in &queue {
        println!("  #{} {} {} {}", entry.id, entry.rule, entry.path, entry.excerpt);
    }
    check(
        queue.iter().any(|entry| entry.rule == "aws-access-key")
            && queue.iter().any(|entry| entry.rule == "private-key-block")
            && queue.iter().any(|entry| entry.rule == "credential-assignment"),
        "敏感规则三类都命中",
        &mut passed,
    );
    check(
        queue.iter().all(|entry| {
            entry.status == QUARANTINE_STATUS_PENDING
                && !entry.excerpt.contains(AWS_TEST_SUFFIX)
                && !entry.excerpt.contains(CREDENTIAL_TEST_VALUE)
        }),
        "隔离记录只存掩码片段",
        &mut passed,
    );
    if let Some(first) = queue.first() {
        let released = release_quarantined(&store, first.id).await?;
        check(released, "隔离条目可人工放行", &mut passed);
    }
    if let Some(second) = queue.get(1) {
        let dropped = drop_quarantined(&store, second.id).await?;
        check(dropped, "隔离条目可丢弃", &mut passed);
    }
    let after_queue = list_quarantine(store.pool(), SOURCE_DOCS).await?;
    check(
        after_queue.len() == queue.len().saturating_sub(1)
            && after_queue
                .first()
                .map(|entry| entry.status == QUARANTINE_STATUS_RELEASED)
                .unwrap_or(false),
        "放行与丢弃只改状态/行数",
        &mut passed,
    );

    // ---- AC4：删除需二次确认，删除后切片/符号/向量/FTS 全部清掉 ----
    let Some(document_id) = markdown.document_id.clone() else {
        return Err("Markdown 文档没有落库，后续删除验收无法进行".into());
    };
    sqlx::query(
        "INSERT INTO kb_vector (chunk_id, model, dim, vec) \
         SELECT id, ?, 1, X'00' FROM kb_chunk WHERE document_id = ? LIMIT 1",
    )
    .bind("acceptance-fake")
    .bind(&document_id)
    .execute(store.pool())
    .await?;
    let fts_before = fts_hits(store.pool(), TERM_MARKDOWN).await?;
    check(fts_before > 0, "AC4 删除前 FTS 可命中", &mut passed);

    let denied = delete_document(&store, SOURCE_DOCS, "handbook.md", false).await;
    check(
        matches!(denied, Err(KnowledgeError::Policy(_))),
        "AC4 未确认删除被拒绝（Policy）",
        &mut passed,
    );
    let removed = delete_document(&store, SOURCE_DOCS, "handbook.md", true).await?;
    check(removed == 1, "AC4 确认后删除 1 个文档", &mut passed);

    let chunks_left = count_by_document(
        store.pool(),
        "SELECT COUNT(*) FROM kb_chunk WHERE document_id = ?",
        &document_id,
    )
    .await?;
    let symbols_left = count_by_document(
        store.pool(),
        "SELECT COUNT(*) FROM kb_symbol WHERE document_id = ?",
        &document_id,
    )
    .await?;
    let vectors_left: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM kb_vector").fetch_one(store.pool()).await?;
    let fts_after = fts_hits(store.pool(), TERM_MARKDOWN).await?;
    let document_rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM kb_document WHERE source_id = ? AND path = ?")
            .bind(SOURCE_DOCS)
            .bind("handbook.md")
            .fetch_one(store.pool())
            .await?;
    let remaining_hits = search_documents(store.pool(), SOURCE_DOCS, TERM_MARKDOWN, 0).await?;
    let citation_after = resolve_citation(
        store.pool(),
        SOURCE_DOCS,
        "handbook.md",
        markdown_target.as_ref().map(|_| 0).unwrap_or(0),
    )
    .await?;
    println!(
        "删除后: 文档 {} / 切片 {} / 符号 {} / 向量 {} / FTS {}",
        document_rows, chunks_left, symbols_left, vectors_left, fts_after
    );
    check(
        document_rows == 0 && chunks_left == 0 && symbols_left == 0 && vectors_left == 0,
        "AC4 级联清空（文档/切片/符号/向量）",
        &mut passed,
    );
    check(fts_after == 0, "AC4 FTS 索引同步清空", &mut passed);
    check(remaining_hits.is_empty(), "AC4 删除后检索不到", &mut passed);
    // 引用查询即使给了不存在的序号也必须返回空，而不是报错或回旧内容。
    check(citation_after.is_none(), "AC4 删除后引用查询为空", &mut passed);
    // FTS 外部内容表完整性自检：删除触发器写错时这里会报错。
    sqlx::query("INSERT INTO kb_chunk_fts(kb_chunk_fts) VALUES('integrity-check')")
        .execute(store.pool())
        .await?;
    check(true, "AC4 FTS 完整性自检通过", &mut passed);

    // ---- 收口 ----
    let status: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM kb_document WHERE source_id = ?), \
                (SELECT COUNT(*) FROM kb_chunk), \
                (SELECT COUNT(*) FROM kb_source)",
    )
    .bind(SOURCE_DOCS)
    .fetch_one(store.pool())
    .await?;
    println!("收口: 文档 {} / 切片 {} / 来源 {}", status.0, status.1, status.2);
    println!("{}", if passed { "验收结论: 全部通过" } else { "验收结论: 存在失败项" });
    if passed { Ok(()) } else { Err("验收存在失败项".into()) }
}

/// 打开验收库；先删上一轮产物，保证每次都是干净库。
async fn open_fresh_store(base: &Path) -> Result<KnowledgeStore, KnowledgeError> {
    std::fs::create_dir_all(base)?;
    let db = base.join("knowledge.db");
    for suffix in ["", "-wal", "-shm"] {
        let candidate = PathBuf::from(format!("{}{suffix}", db.display()));
        let _ = std::fs::remove_file(candidate);
    }
    KnowledgeStore::open(&db).await
}

/// 导入一份固定样本：路径相对名 + 绝对路径都由样本目录拼出。
async fn import_file(
    store: &KnowledgeStore,
    source_id: &str,
    relative: &str,
    local_only: bool,
) -> Result<ImportSummary, KnowledgeError> {
    let base = store
        .path()
        .parent()
        .ok_or_else(|| KnowledgeError::Policy("知识库路径没有父目录".to_string()))?;
    let absolute = base.join("fixtures").join(relative);
    let request = ImportRequest {
        source_id,
        path: relative,
        absolute: &absolute,
        format: ImportFormat::from_path(relative),
        local_only,
        fallback_title: None,
    };
    import_document(store, &request).await
}

/// 按切片序号回查引用；`text` 用于确认回查内容与原命中一致。
async fn resolve_hit(
    pool: &SqlitePool,
    path: &str,
    ordinal: i64,
    text: &str,
) -> Result<Option<CitationTarget>, KnowledgeError> {
    let target = resolve_citation(pool, &path_source(), path, ordinal).await?;
    Ok(target.filter(|item| item.text == text))
}

/// 验收来源名；单独抽函数是为了让 [`resolve_hit`] 少一个参数。
fn path_source() -> String {
    SOURCE_DOCS.to_string()
}

/// 原文行区间与切片正文逐字一致：引用回链的核心断言。
fn slice_matches(path: &Path, target: &CitationTarget) -> Result<bool, std::io::Error> {
    let content = std::fs::read_to_string(path)?;
    let lines: Vec<&str> = content.lines().collect();
    if target.start_line == 0
        || target.end_line < target.start_line
        || target.end_line > lines.len()
    {
        return Ok(false);
    }
    Ok(lines[target.start_line - 1..target.end_line].join("\n") == target.text)
}

/// FTS 命中数；用于删除前后对照。
async fn fts_hits(pool: &SqlitePool, term: &str) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT COUNT(*) FROM kb_chunk_fts WHERE kb_chunk_fts MATCH ?")
        .bind(term)
        .fetch_one(pool)
        .await
}

/// 按文档主键计数；SQL 由调用方给，参数固定一个 `document_id`。
async fn count_by_document(
    pool: &SqlitePool,
    sql: &str,
    document_id: &str,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(sql).bind(document_id).fetch_one(pool).await
}

/// 打印一条验收结果并累计失败标志。
fn check(ok: bool, label: &str, passed: &mut bool) {
    if ok {
        println!("[PASS] {label}");
    } else {
        println!("[FAIL] {label}");
        *passed = false;
    }
}

/// 写三份格式样本、一份仅本地样本、一份敏感样本（覆盖写，保证可重复运行）。
fn write_fixtures(dir: &Path) -> Result<(), std::io::Error> {
    std::fs::write(
        dir.join("handbook.md"),
        "# 冷咖啡手册\n\n\
         这是一份用于文档导入验收的手册，正文关键词 zzdocmdalpha 只出现一次。\n\n\
         ## 安装\n\n\
         安装步骤见下：先解压，再运行。\n\n\
         ### 依赖\n\n\
         - Rust 1.85\n\
         - SQLite 3.45\n\n\
         ## 命令表\n\n\
         | 命令 | 说明 |\n\
         | --- | --- |\n\
         | scan | 扫描仓库，关键词 zzdocmdtable |\n\
         | index | 建立索引 |\n\
         | status | 查看状态 |\n",
    )?;
    std::fs::write(
        dir.join("notes.txt"),
        "纯文本没有标题结构，整篇按固定行窗口切块。\n\n\
         第三行开始记录关键内容：zzdoctxtline 是这篇文本的检索锚点。\n\n\
         第五行继续补充说明，保证切片覆盖到锚点之后的上下文。\n",
    )?;
    std::fs::write(
        dir.join("guide.html"),
        "<!DOCTYPE html>\n\
         <html>\n\
         <head><title>冷咖啡网页指南</title></head>\n\
         <body>\n\
         <h1>网页指南</h1>\n\
         <h2>安装</h2>\n\
         <p>网页版安装说明，检索词 zzdochtmlalpha。</p>\n\
         <h2>参数表</h2>\n\
         <table>\n\
         <tr><th>参数</th><th>取值</th></tr>\n\
         <tr><td>模式</td><td>zzdochtmltable</td></tr>\n\
         </table>\n\
         </body>\n\
         </html>\n",
    )?;
    std::fs::write(
        dir.join("local.md"),
        "# 仅本地文档\n\n\
         这段正文含唯一词 zzdoclocalalpha，只允许留在本地库里。\n\n\
         ## 备注\n\n\
         远程接口拿到的只能是占位符。\n",
    )?;
    std::fs::write(
        dir.join("secret.md"),
        "# 凭据样本\n\n\
         这段正文包含检索词 zzdocsecretalpha，但整篇不应入库。\n\n\
         aws_access_key_id = AKIAABCDEFGHIJKLMNOP\n\
         password=Sup3rSecretValue\n\
         -----BEGIN RSA PRIVATE KEY-----\n",
    )?;
    Ok(())
}
