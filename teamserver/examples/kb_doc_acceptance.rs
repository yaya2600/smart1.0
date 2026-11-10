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

/// DOCX 正文里的唯一词。
const TERM_DOCX: &str = "zzdocxalpha";
/// DOCX 表格里的唯一词。
const TERM_DOCX_TABLE: &str = "zzdocxtable";
/// PDF 第一页里的唯一词。
const TERM_PDF_PAGE_ONE: &str = "zzdocpdfpage";
/// PDF 第二页里的唯一词。
const TERM_PDF_PAGE_TWO: &str = "zzdocpdfsecond";
/// DOCX 一级标题文本；导入后应成为文档标题。
const TITLE_DOCX: &str = "导入验收手册";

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

    // ---- AC1：二进制格式（DOCX / PDF）导入 ----
    let docx = import_file(&store, SOURCE_DOCS, "manual.docx", false).await?;
    let pdf = import_file(&store, SOURCE_DOCS, "paper.pdf", false).await?;
    println!("导入: docx 切片 {} / 符号 {} / 标题「{}」", docx.chunks, docx.symbols, docx.title);
    println!("导入: pdf 切片 {} / 符号 {} / 标题「{}」", pdf.chunks, pdf.symbols, pdf.title);
    check(
        docx.imported
            && docx.document_id.is_some()
            && docx.chunks > 0
            && docx.symbols >= 2
            && docx.title == TITLE_DOCX,
        "AC1 DOCX 导入（ZIP 解包 + 标题/表格）",
        &mut passed,
    );
    // PDF 标题不用「第 1 页」面包屑，一律回退文件名（见 parse::pick_title）。
    check(
        pdf.imported && pdf.document_id.is_some() && pdf.chunks > 0 && pdf.title == "paper",
        "AC1 PDF 导入（逐页抽取 + 文件名标题）",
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

    let docx_hits = search_documents(store.pool(), SOURCE_DOCS, TERM_DOCX, 0).await?;
    let docx_hit = docx_hits.first().cloned();
    check(
        docx_hit.as_ref().map(|hit| hit.path == "manual.docx").unwrap_or(false),
        "AC1 DOCX 正文检索命中",
        &mut passed,
    );

    let docx_table_hits = search_documents(store.pool(), SOURCE_DOCS, TERM_DOCX_TABLE, 0).await?;
    check(
        docx_table_hits.first().map(|hit| hit.kind.as_str() == "table").unwrap_or(false),
        "AC1 DOCX 表格整片入库",
        &mut passed,
    );

    let pdf_hits = search_documents(store.pool(), SOURCE_DOCS, TERM_PDF_PAGE_ONE, 0).await?;
    let pdf_hit = pdf_hits.first().cloned();
    check(
        pdf_hit
            .as_ref()
            .map(|hit| {
                hit.path == "paper.pdf" && hit.symbol.as_deref().unwrap_or("").contains("第 1 页")
            })
            .unwrap_or(false),
        "AC1 PDF 正文检索命中（页面包屑）",
        &mut passed,
    );

    let pdf_second_hits = search_documents(store.pool(), SOURCE_DOCS, TERM_PDF_PAGE_TWO, 0).await?;
    check(
        pdf_second_hits
            .first()
            .map(|hit| hit.symbol.as_deref().unwrap_or("").contains("第 2 页"))
            .unwrap_or(false),
        "AC1 PDF 第二页独立成片",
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

    // 二进制格式没有可直接对拍的 UTF-8 原文行号：断言引用正文仍是原命中文本。
    let docx_target = match docx_hit.as_ref() {
        Some(hit) => resolve_hit(store.pool(), &hit.path, hit.ordinal, hit.text.as_str()).await?,
        None => None,
    };
    check(
        docx_target
            .as_ref()
            .map(|target| target.start_line > 0 && target.text.contains(TERM_DOCX))
            .unwrap_or(false),
        "AC2 DOCX 引用回链到抽取文本行区间",
        &mut passed,
    );
    let pdf_target = match pdf_hit.as_ref() {
        Some(hit) => resolve_hit(store.pool(), &hit.path, hit.ordinal, hit.text.as_str()).await?,
        None => None,
    };
    check(
        pdf_target
            .as_ref()
            .map(|target| target.start_line > 0 && target.text.contains(TERM_PDF_PAGE_ONE))
            .unwrap_or(false),
        "AC2 PDF 引用回链到抽取文本行区间",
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
    write_binary_fixtures(dir)?;
    Ok(())
}

/// ZIP 本地文件头签名（`PK\x03\x04`）。
const ZIP_LOCAL_SIGNATURE: [u8; 4] = [0x50, 0x4B, 0x03, 0x04];
/// ZIP 中央目录条目签名（`PK\x01\x02`）。
const ZIP_CENTRAL_SIGNATURE: [u8; 4] = [0x50, 0x4B, 0x01, 0x02];
/// ZIP 中央目录结束签名（`PK\x05\x06`）。
const ZIP_EOCD_SIGNATURE: [u8; 4] = [0x50, 0x4B, 0x05, 0x06];
/// ZIP 版本字段值：2.0。
const ZIP_VERSION: u16 = 20;
/// ZIP 通用位标记：0 = 不加密、无数据描述符。
const ZIP_FLAGS_NONE: u16 = 0;
/// ZIP 压缩方法：0 = stored（原样存放；验收只要求能解开）。
const ZIP_METHOD_STORED: u16 = 0;
/// ZIP 修改时间字段：0 = 不关心（导入路径不读）。
const ZIP_DOS_TIME: u16 = 0;
/// ZIP 修改日期字段：0 = 不关心。
const ZIP_DOS_DATE: u16 = 0;
/// ZIP CRC32 字段：0 = 占位（导入路径不校验）。
const ZIP_CRC_PLACEHOLDER: u32 = 0;
/// ZIP 额外字段长度：0 = 没有额外字段。
const ZIP_EXTRA_LEN: u16 = 0;
/// ZIP 注释长度：0 = 没有注释。
const ZIP_COMMENT_LEN: u16 = 0;
/// ZIP 磁盘号：0 = 单磁盘。
const ZIP_DISK_NUMBER: u16 = 0;
/// ZIP 内部属性：0 = 文本文件。
const ZIP_INTERNAL_ATTRS: u16 = 0;
/// ZIP 外部属性：0 = 不设置（导入路径不读）。
const ZIP_EXTERNAL_ATTRS: u32 = 0;
/// DOCX 正文在 ZIP 内的固定路径。
const DOCX_BODY_PATH: &str = "word/document.xml";
/// PDF 文件头；解析器用它判定文件类型。
const PDF_HEADER: &str = "%PDF-1.4\n";
/// PDF 页面对象起始号：1 号是目录、2 号是页树，3 号起每页占两个对象。
const PDF_FIRST_PAGE_OBJECT: u32 = 3;

/// 写 DOCX / PDF 两份二进制样本（覆盖写，保证可重复运行）。
fn write_binary_fixtures(dir: &Path) -> Result<(), std::io::Error> {
    std::fs::write(dir.join("manual.docx"), build_docx_fixture())?;
    std::fs::write(dir.join("paper.pdf"), build_pdf_fixture())?;
    Ok(())
}

/// 构造 stored 条目 ZIP；结构与 `docx.rs` 单测里的夹具一致。
fn build_stored_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut output: Vec<u8> = Vec::new();
    let mut directory: Vec<u8> = Vec::new();
    for (name, payload) in files {
        let local_offset = output.len() as u32;
        output.extend_from_slice(&ZIP_LOCAL_SIGNATURE);
        output.extend_from_slice(&ZIP_VERSION.to_le_bytes());
        output.extend_from_slice(&ZIP_FLAGS_NONE.to_le_bytes());
        output.extend_from_slice(&ZIP_METHOD_STORED.to_le_bytes());
        output.extend_from_slice(&ZIP_DOS_TIME.to_le_bytes());
        output.extend_from_slice(&ZIP_DOS_DATE.to_le_bytes());
        output.extend_from_slice(&ZIP_CRC_PLACEHOLDER.to_le_bytes());
        output.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        output.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        output.extend_from_slice(&(name.len() as u16).to_le_bytes());
        output.extend_from_slice(&ZIP_EXTRA_LEN.to_le_bytes());
        output.extend_from_slice(name.as_bytes());
        output.extend_from_slice(payload);

        directory.extend_from_slice(&ZIP_CENTRAL_SIGNATURE);
        directory.extend_from_slice(&ZIP_VERSION.to_le_bytes());
        directory.extend_from_slice(&ZIP_VERSION.to_le_bytes());
        directory.extend_from_slice(&ZIP_FLAGS_NONE.to_le_bytes());
        directory.extend_from_slice(&ZIP_METHOD_STORED.to_le_bytes());
        directory.extend_from_slice(&ZIP_DOS_TIME.to_le_bytes());
        directory.extend_from_slice(&ZIP_DOS_DATE.to_le_bytes());
        directory.extend_from_slice(&ZIP_CRC_PLACEHOLDER.to_le_bytes());
        directory.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        directory.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        directory.extend_from_slice(&(name.len() as u16).to_le_bytes());
        directory.extend_from_slice(&ZIP_EXTRA_LEN.to_le_bytes());
        directory.extend_from_slice(&ZIP_COMMENT_LEN.to_le_bytes());
        directory.extend_from_slice(&ZIP_DISK_NUMBER.to_le_bytes());
        directory.extend_from_slice(&ZIP_INTERNAL_ATTRS.to_le_bytes());
        directory.extend_from_slice(&ZIP_EXTERNAL_ATTRS.to_le_bytes());
        directory.extend_from_slice(&local_offset.to_le_bytes());
        directory.extend_from_slice(name.as_bytes());
    }
    let directory_offset = output.len() as u32;
    output.extend_from_slice(&directory);
    output.extend_from_slice(&ZIP_EOCD_SIGNATURE);
    output.extend_from_slice(&ZIP_DISK_NUMBER.to_le_bytes());
    output.extend_from_slice(&ZIP_DISK_NUMBER.to_le_bytes());
    output.extend_from_slice(&(files.len() as u16).to_le_bytes());
    output.extend_from_slice(&(files.len() as u16).to_le_bytes());
    output.extend_from_slice(&(directory.len() as u32).to_le_bytes());
    output.extend_from_slice(&directory_offset.to_le_bytes());
    output.extend_from_slice(&ZIP_COMMENT_LEN.to_le_bytes());
    output
}

/// 最小 DOCX：一级标题、正文段落（含唯一词）、二级标题、两行表格。
fn build_docx_fixture() -> Vec<u8> {
    let xml = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        "<w:body>",
        r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>导入验收手册</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>正文段落，关键词 zzdocxalpha 只出现一次。</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Heading2"/></w:pPr><w:r><w:t>参数表</w:t></w:r></w:p>"#,
        r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>名称</w:t></w:r></w:p></w:tc>"#,
        r#"<w:tc><w:p><w:r><w:t>取值</w:t></w:r></w:p></w:tc></w:tr>"#,
        r#"<w:tr><w:tc><w:p><w:r><w:t>模式</w:t></w:r></w:p></w:tc>"#,
        r#"<w:tc><w:p><w:r><w:t>zzdocxtable</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
        "</w:body></w:document>"
    );
    build_stored_zip(&[(DOCX_BODY_PATH, xml.as_bytes())])
}

/// 最小两页 PDF：每页一条未压缩内容流，各带一个唯一检索词。
fn build_pdf_fixture() -> Vec<u8> {
    let pages: Vec<Vec<u8>> = vec![
        b"BT /F1 12 Tf 72 720 Td (PDF acceptance page one zzdocpdfpage) Tj ET".to_vec(),
        b"BT /F1 12 Tf 72 720 Td (PDF acceptance page two zzdocpdfsecond) Tj ET".to_vec(),
    ];
    let mut objects: Vec<Vec<u8>> = Vec::new();
    let kids: Vec<String> = (0..pages.len())
        .map(|index| format!("{} 0 R", PDF_FIRST_PAGE_OBJECT + index as u32 * 2))
        .collect();
    objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    objects.push(
        format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), pages.len())
            .into_bytes(),
    );
    for (index, page) in pages.iter().enumerate() {
        let page_number = PDF_FIRST_PAGE_OBJECT + index as u32 * 2;
        let content_number = page_number + 1;
        objects.push(
            format!("<< /Type /Page /Parent 2 0 R /Contents {content_number} 0 R >>").into_bytes(),
        );
        let mut content = format!("<< /Length {} >>\nstream\n", page.len()).into_bytes();
        content.extend_from_slice(page);
        content.extend_from_slice(b"\nendstream");
        objects.push(content);
    }
    let mut file = PDF_HEADER.as_bytes().to_vec();
    for (index, body) in objects.iter().enumerate() {
        file.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
        file.extend_from_slice(body);
        file.extend_from_slice(b"\nendobj\n");
    }
    file.extend_from_slice(b"trailer\n<< /Root 1 0 R >>\n%%EOF\n");
    file
}
