//! 知识库 M5 验收（bead `red-cell-c2-wtn5s.33`）：本仓库真跑一次索引 + repo map
//! + 10 条定位查询，再用一个隔离的临时 git 仓库验证「改一个文件只处理该文件」。
//!
//! 用法：
//! ```text
//! cargo run -p red-cell --example kb_acceptance -- [仓库根目录]
//! ```
//! 不传参时用本 crate 的上一级目录（即仓库根）。验收产物落在
//! `<root>/.artifacts/kb-acceptance/knowledge.db`，每次运行前删除重建。

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use red_cell::ai::kb::{
    ChangeKind, KnowledgeError, KnowledgeStore, REPO_MAP_DEFAULT_TOKENS, build_repo_map,
    index_source, knowledge_status, scan_source,
};

/// 验收用的来源标识；与团队库的 `ts_*` 表无关。
const ACCEPTANCE_SOURCE_ID: &str = "repo:smartlink";
/// 定位查询清单：符号名 → 期望命中的文件:行号。
const LOCATE_TERMS: [&str; 10] = [
    "UdpChannelMux",
    "store_file",
    "extract_symbols",
    "detect_git_revision",
    "split_into_chunks",
    "KnowledgeStore",
    "RepoMap",
    "scan_source",
    "knowledge_status",
    "index_source",
];

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".."));
    let root = root.canonicalize()?;
    println!("仓库根目录: {}", root.display());

    let store = open_fresh_store(&root).await?;
    let mut passed = true;

    // ---- AC1：本仓库索引完成且 status=ready ----
    let scan_started = Instant::now();
    let plan = scan_source(store.pool(), ACCEPTANCE_SOURCE_ID, &root, None).await?;
    let scan_elapsed = scan_started.elapsed();
    let added_count = plan.changes.iter().filter(|item| item.kind == ChangeKind::Added).count();
    println!(
        "扫描: 候选 {} 个文件（新增 {}，跳过 {}，失败 {}），耗时 {:.1}s",
        plan.changes.len(),
        added_count,
        plan.skipped.len(),
        plan.failures.len(),
        scan_elapsed.as_secs_f64()
    );

    let index_started = Instant::now();
    let summary = index_source(&store, &plan).await?;
    let index_elapsed = index_started.elapsed();
    println!(
        "索引: 新增 {} / 更新 {} / 未变 {} / 删除 {}，切片 {}，失败 {}，耗时 {:.1}s",
        summary.added,
        summary.updated,
        summary.unchanged,
        summary.deleted,
        summary.chunks,
        summary.failures,
        index_elapsed.as_secs_f64()
    );

    let revision = scan_revision(&root);
    let status = knowledge_status(store.pool(), ACCEPTANCE_SOURCE_ID, revision.as_deref()).await?;
    let Some(status) = status else {
        return Err("kb_source 未落库，索引没有生效".into());
    };
    let db_bytes = std::fs::metadata(store.path())?.len();
    println!(
        "状态: {} / 文档 {} / 切片 {} / 符号 {} / revision {} / 库 {:.2} MB",
        status.status,
        status.documents,
        status.chunks,
        status.symbols,
        status.revision.as_deref().unwrap_or("<无>"),
        db_bytes as f64 / 1024.0 / 1024.0
    );
    if status.status != "ready" {
        println!("[FAIL] AC1 状态不是 ready");
        passed = false;
    } else {
        println!("[PASS] AC1 status=ready");
    }

    // ---- AC2：10 条定位查询命中文件:行号 ----
    let mut located = 0usize;
    for term in LOCATE_TERMS {
        let hits = locate(store.pool(), term).await?;
        match hits.first() {
            Some((path, line, kind)) => {
                located += 1;
                println!("  {term} -> {path}:{line} ({kind})");
                if hits.len() > 1 {
                    println!("      其它命中: {}", hits.len() - 1);
                }
            }
            None => println!("  {term} -> 未命中"),
        }
    }
    if located == LOCATE_TERMS.len() {
        println!("[PASS] AC2 {located}/10 条定位查询命中");
    } else {
        println!("[FAIL] AC2 只命中 {located}/10");
        passed = false;
    }

    // ---- AC4：repo map 不超预算 ----
    let map = build_repo_map(store.pool(), ACCEPTANCE_SOURCE_ID, REPO_MAP_DEFAULT_TOKENS).await?;
    println!(
        "repo map: {} 文件 / {} token（预算 {}）/ 截断 {}",
        map.files, map.tokens, REPO_MAP_DEFAULT_TOKENS, map.truncated
    );
    let sample: Vec<&str> = map.text.lines().take(3).collect();
    for line in sample {
        println!("  | {line}");
    }
    if map.tokens <= REPO_MAP_DEFAULT_TOKENS {
        println!("[PASS] AC4 repo map 在预算内");
    } else {
        println!("[FAIL] AC4 repo map 超预算");
        passed = false;
    }

    // ---- AC3：隔离仓库里改一个文件，增量只处理该文件 ----
    if fixture_incremental().await? {
        println!("[PASS] AC3 增量只处理被改动的文件");
    } else {
        println!("[FAIL] AC3 增量处理范围不符");
        passed = false;
    }

    println!("{}", if passed { "验收结论: 全部通过" } else { "验收结论: 存在失败项" });
    if passed { Ok(()) } else { Err("验收存在失败项".into()) }
}

/// 打开验收库；先删掉上一轮产物，保证统计口径是「首次全量索引」。
async fn open_fresh_store(root: &Path) -> Result<KnowledgeStore, KnowledgeError> {
    let dir = root.join(".artifacts").join("kb-acceptance");
    std::fs::create_dir_all(&dir)?;
    let db = dir.join("knowledge.db");
    for suffix in ["", "-wal", "-shm"] {
        let candidate = PathBuf::from(format!("{}{suffix}", db.display()));
        let _ = std::fs::remove_file(candidate);
    }
    KnowledgeStore::open(&db).await
}

/// 读当前 HEAD；非 git 目录返回 `None`。
fn scan_revision(root: &Path) -> Option<String> {
    let output =
        Command::new("git").arg("-C").arg(root).args(["rev-parse", "HEAD"]).output().ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// 定位一条符号：优先精确符号名，退回切片正文模糊匹配。
/// 返回 `(文件路径, 起始行, 命中方式)`，按路径长度升序（越浅越优先）。
async fn locate(
    pool: &sqlx::SqlitePool,
    term: &str,
) -> Result<Vec<(String, i64, String)>, KnowledgeError> {
    let symbols: Vec<(String, i64, String)> = sqlx::query_as(
        "SELECT d.path, s.start_line, s.kind FROM kb_symbol s \
         JOIN kb_document d ON d.id = s.document_id \
         WHERE d.source_id = ? AND s.name = ? \
         ORDER BY length(d.path), d.path, s.start_line LIMIT 5",
    )
    .bind(ACCEPTANCE_SOURCE_ID)
    .bind(term)
    .fetch_all(pool)
    .await?;
    if !symbols.is_empty() {
        return Ok(symbols);
    }
    let pattern = format!("%{term}%");
    let chunks: Vec<(String, i64)> = sqlx::query_as(
        "SELECT d.path, COALESCE(c.start_line, 1) FROM kb_chunk c \
         JOIN kb_document d ON d.id = c.document_id \
         WHERE d.source_id = ? AND c.text LIKE ? \
         ORDER BY length(d.path), d.path, c.ordinal LIMIT 5",
    )
    .bind(ACCEPTANCE_SOURCE_ID)
    .bind(pattern)
    .fetch_all(pool)
    .await?;
    Ok(chunks.into_iter().map(|(path, line)| (path, line, "切片".to_string())).collect())
}

/// 建一个三文件临时 git 仓库，索引一次，再改并提交一个文件，看增量范围。
async fn fixture_incremental() -> Result<bool, Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    run_git(root, &["init", "--quiet"])?;
    std::fs::write(root.join("a.rs"), "fn a() {}\n")?;
    std::fs::write(root.join("b.rs"), "fn bbb() {}\n")?;
    std::fs::write(root.join("c.rs"), "fn c() {}\n")?;
    run_git(root, &["add", "-A"])?;
    run_git(root, &["commit", "--quiet", "-m", "init"])?;

    let store = KnowledgeStore::open(root.join("knowledge.db")).await?;
    let plan = scan_source(store.pool(), "repo:fixture", root, None).await?;
    index_source(&store, &plan).await?;

    // 等长改写：让 mtime+字节数快路径失效后仍必须由 git 增量点名。
    std::fs::write(root.join("b.rs"), "fn baz() {}\n")?;
    run_git(root, &["commit", "--quiet", "-am", "tweak"])?;
    let rescanned = scan_source(store.pool(), "repo:fixture", root, None).await?;
    let updated: Vec<&str> = rescanned
        .changes
        .iter()
        .filter(|item| item.kind == ChangeKind::Updated)
        .map(|item| item.path.as_str())
        .collect();
    let unchanged =
        rescanned.changes.iter().filter(|item| item.kind == ChangeKind::Unchanged).count();
    println!("增量: 更新 {updated:?} / 未变 {unchanged}");
    Ok(updated == vec!["b.rs"] && unchanged == 2)
}

/// 跑一条 git 子进程；失败时把 stderr 原样带回，便于定位环境问题。
/// 统一固定身份与签名设置，避免验收机未配置 git 时失败。
fn run_git(root: &Path, args: &[&str]) -> Result<(), Box<dyn std::error::Error>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "-c",
            "user.name=kb-acceptance",
            "-c",
            "user.email=kb-acceptance@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()?;
    if !output.status.success() {
        return Err(
            format!("git {args:?} 失败: {}", String::from_utf8_lossy(&output.stderr)).into()
        );
    }
    Ok(())
}
