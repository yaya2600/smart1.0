//! repo map：把整个知识库压成「每文件一行」的清单，供 AI 建立全仓视角。
//!
//! 一行包含四样东西：相对路径、语言、前若干顶层符号、文件首段注释摘要。
//! 排序分当前只由「符号数 + 路径深度」决定；引用度（简化 PageRank）与检索
//! 命中数先以字段占位，由 `docs/AI-KNOWLEDGE-PLAN.md` §5.3 的每周重算任务
//! 回填。同分按路径字典序，保证同一份索引每次渲染结果一致。
//!
//! 预算按 token 截断，默认 [`REPO_MAP_DEFAULT_TOKENS`]；换算复用索引模块的
//! [`KNOWLEDGE_TOKEN_CHARS_PER_TOKEN`]，不额外假设分词器。
//!
//! 为什么回读磁盘取摘要：`kb_document` 不存文件头文本，而索引库本身是
//! 「可丢弃」数据；为摘要加一版 schema 迁移不划算。repo map 按周重算，
//! 每个文件只读前 [`REPO_MAP_COMMENT_HEAD_LINES`] 行，成本可接受。

use std::path::Path;

use sqlx::SqlitePool;
use tokio::io::AsyncBufReadExt;

use super::index::KNOWLEDGE_TOKEN_CHARS_PER_TOKEN;
use super::schema::KnowledgeError;

/// repo map 默认 token 预算；对应计划 §5.3 的 20k。
pub const REPO_MAP_DEFAULT_TOKENS: usize = 20_000;
/// 单文件最多展示的顶层符号数；再多对“认路”没有帮助，只会挤占预算。
pub const REPO_MAP_MAX_SYMBOLS_PER_FILE: usize = 8;
/// 回读文件头部时最多读取的行数；摘要只取这些行里的首个注释块。
pub const REPO_MAP_COMMENT_HEAD_LINES: usize = 6;
/// 摘要字符上限；超出直接截断，避免单个文件吃掉整条预算。
pub const REPO_MAP_SUMMARY_MAX_CHARS: usize = 160;

/// 每个符号在排序分里的权重。
const REPO_MAP_SCORE_PER_SYMBOL: u64 = 10;
/// 每次被引用在排序分里的权重；首版引用度恒为 0，权重先定稿。
const REPO_MAP_SCORE_PER_REFERENCE: u64 = 4;
/// 每次检索命中在排序分里的权重；首版命中数恒为 0，权重先定稿。
const REPO_MAP_SCORE_PER_HIT: u64 = 2;
/// 每多一层目录的排序分惩罚；仓根文件更容易是入口。
const REPO_MAP_SCORE_DEPTH_PENALTY: u64 = 1;

/// 注释前缀，按「长到短」排列；`//!`、`///` 必须先于 `//` 命中。
const REPO_MAP_COMMENT_PREFIXES: [&str; 7] = ["//!", "///", "//", "/*", "*", "#", "--"];

/// repo map 里的一行；一次渲染只读、不写回库。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapEntry {
    /// 相对来源根目录的路径，统一用 `/` 分隔。
    pub path: String,
    /// 语言标识；与 `kb_document.lang` 一致，未知为 `None`。
    pub lang: Option<String>,
    /// 按起始行排序的顶层符号名；最多 [`REPO_MAP_MAX_SYMBOLS_PER_FILE`] 个。
    pub top_symbols: Vec<String>,
    /// 文件首段注释压成的一行摘要；没有注释或读盘失败为 `None`。
    pub summary: Option<String>,
    /// 文件被其它文件引用的次数；首版恒为 0，留给每周重算任务回填。
    pub references: u64,
    /// 文件被检索命中的累计次数；首版恒为 0，同上。
    pub hits: u64,
}

/// 一次渲染的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoMap {
    /// 换行分隔的清单；空库为空串，且不含尾随换行。
    pub text: String,
    /// 各行估算 token 数之和（逐行向上取整，偏保守）。
    pub tokens: usize,
    /// 实际进入清单的文件数；被预算截掉的条目不计入。
    pub files: usize,
    /// 是否有条目因预算不足被丢弃。
    pub truncated: bool,
}

/// 按预算渲染 repo map；纯函数，不做 IO，便于单测与复用。
///
/// 排序：分数降序，同分按路径字典序升序。预算按排序一次性截断——某个条目
/// 放不下就停止，不再挑后面的小条目补位，保证“先看最重要的”这一语义。
pub fn render_repo_map(entries: &[MapEntry], budget_tokens: usize) -> RepoMap {
    let mut ordered: Vec<&MapEntry> = entries.iter().collect();
    ordered.sort_by(|left, right| {
        entry_score(right).cmp(&entry_score(left)).then_with(|| left.path.cmp(&right.path))
    });

    let mut lines: Vec<String> = Vec::new();
    let mut tokens = 0usize;
    let mut truncated = false;
    for entry in ordered {
        let line = render_entry_line(entry);
        let line_tokens = estimate_tokens(&line);
        // 用 `>` 而不是 `>=`：恰好用满预算应当收下。
        if tokens + line_tokens > budget_tokens {
            truncated = true;
            break;
        }
        tokens += line_tokens;
        lines.push(line);
    }

    RepoMap { text: lines.join("\n"), tokens, files: lines.len(), truncated }
}

/// 从知识库读文档与符号并生成 repo map。
///
/// 来源不存在或没有文档时返回空 map（不报错）：调用方通常是检索工具，
/// 空结果比错误更容易处理。摘要回读失败只让该行少一段注释，不阻断整张图。
pub async fn build_repo_map(
    pool: &SqlitePool,
    source_id: &str,
    budget_tokens: usize,
) -> Result<RepoMap, KnowledgeError> {
    // root 用于回读文件头；纯内存来源没有 root，`flatten` 后为 None。
    let root: Option<String> =
        sqlx::query_scalar::<_, Option<String>>("SELECT root FROM kb_source WHERE id = ?")
            .bind(source_id)
            .fetch_optional(pool)
            .await?
            .flatten();

    // 一次 LEFT JOIN 取完文档与符号：无符号的文档也会保留一行。
    // 按路径排序保证同文档的行连续，Rust 侧顺序分组即可，不做 N+1 查询。
    let rows: Vec<(String, String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT d.id, d.path, d.lang, s.name \
         FROM kb_document d LEFT JOIN kb_symbol s ON s.document_id = d.id \
         WHERE d.source_id = ? ORDER BY d.path, s.start_line, s.name",
    )
    .bind(source_id)
    .fetch_all(pool)
    .await?;

    let mut entries: Vec<MapEntry> = Vec::new();
    let mut current_document = String::new();
    for (document_id, path, lang, symbol) in rows {
        if document_id != current_document {
            entries.push(MapEntry {
                path,
                lang,
                top_symbols: Vec::new(),
                summary: None,
                references: 0,
                hits: 0,
            });
            current_document = document_id;
        }
        if let Some(name) = symbol
            && let Some(entry) = entries.last_mut()
        {
            push_top_symbol(&mut entry.top_symbols, &name);
        }
    }

    if let Some(root) = root {
        let root = Path::new(&root);
        for entry in &mut entries {
            entry.summary = read_head_summary(&root.join(&entry.path)).await;
        }
    }

    let map = render_repo_map(&entries, budget_tokens);
    tracing::debug!(
        source = %source_id,
        files = map.files,
        tokens = map.tokens,
        truncated = map.truncated,
        "repo map 已生成"
    );
    Ok(map)
}

/// 计算稳定排序分；分数只用于排序，不落库。
fn entry_score(entry: &MapEntry) -> u64 {
    let symbol_part = (entry.top_symbols.len() as u64).saturating_mul(REPO_MAP_SCORE_PER_SYMBOL);
    let reference_part = entry
        .references
        .saturating_mul(REPO_MAP_SCORE_PER_REFERENCE)
        .saturating_add(entry.hits.saturating_mul(REPO_MAP_SCORE_PER_HIT));
    let depth_penalty =
        (entry.path.matches('/').count() as u64).saturating_mul(REPO_MAP_SCORE_DEPTH_PENALTY);
    symbol_part.saturating_add(reference_part).saturating_sub(depth_penalty)
}

/// 渲染单行：`路径 [语言] :: 符号, ...  # 摘要`；缺失部分直接省略。
fn render_entry_line(entry: &MapEntry) -> String {
    let mut line = String::with_capacity(
        entry.path.len()
            + entry.summary.as_ref().map_or(0, String::len)
            + entry.top_symbols.iter().map(String::len).sum::<usize>(),
    );
    line.push_str(&entry.path);
    if let Some(lang) = &entry.lang {
        line.push_str(" [");
        line.push_str(lang);
        line.push(']');
    }
    if !entry.top_symbols.is_empty() {
        line.push_str(" :: ");
        line.push_str(&entry.top_symbols.join(", "));
    }
    if let Some(summary) = &entry.summary {
        line.push_str("  # ");
        line.push_str(summary);
    }
    line
}

/// 收下符号：去重并按上限截断。重复名常见于 `impl` 块与同名函数。
fn push_top_symbol(symbols: &mut Vec<String>, name: &str) {
    if symbols.len() >= REPO_MAP_MAX_SYMBOLS_PER_FILE {
        return;
    }
    if symbols.iter().any(|existing| existing == name) {
        return;
    }
    symbols.push(name.to_string());
}

/// 估算 token 数；与 [`super::index`] 的切片口径保持一致。
fn estimate_tokens(text: &str) -> usize {
    text.chars().count().div_ceil(KNOWLEDGE_TOKEN_CHARS_PER_TOKEN)
}

/// 读文件头部并抽取首个注释块；读失败返回 `None`，不记失败。
async fn read_head_summary(absolute: &Path) -> Option<String> {
    let file = tokio::fs::File::open(absolute).await.ok()?;
    let mut reader = tokio::io::BufReader::new(file);
    let mut head: Vec<String> = Vec::with_capacity(REPO_MAP_COMMENT_HEAD_LINES);
    for _ in 0..REPO_MAP_COMMENT_HEAD_LINES {
        let mut line = String::new();
        let read = reader.read_line(&mut line).await.ok()?;
        if read == 0 {
            break;
        }
        head.push(line.trim_end_matches(['\r', '\n']).to_string());
    }
    summarize_comment_block(&head)
}

/// 把文件头的首个注释块压成一行；遇到代码或空行即结束。
///
/// 开头的空行、shebang、`package`/`use` 等非注释行会被跳过，直到注释出现；
/// 一旦开始收集，遇到非注释行或空行就停，避免把文件后半段也拼进来。
fn summarize_comment_block(head: &[String]) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for raw in head {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            if parts.is_empty() {
                continue;
            }
            break;
        }
        let Some(text) = strip_comment_prefix(trimmed) else {
            if parts.is_empty() {
                continue;
            }
            break;
        };
        if !text.is_empty() {
            parts.push(text);
        }
    }
    if parts.is_empty() {
        return None;
    }
    let joined = parts.join(" ");
    Some(joined.chars().take(REPO_MAP_SUMMARY_MAX_CHARS).collect())
}

/// 去掉注释前缀；shebang 不算注释，返回 `None`。
fn strip_comment_prefix(line: &str) -> Option<&str> {
    if line.starts_with("#!") {
        return None;
    }
    REPO_MAP_COMMENT_PREFIXES.iter().find_map(|prefix| line.strip_prefix(prefix).map(str::trim))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::kb::index::{index_source, scan_source};
    use crate::ai::kb::store::KnowledgeStore;

    /// 造一条测试条目；摘要故意写长，便于触发预算截断。
    fn sample_entry(path: &str, symbol_count: usize) -> MapEntry {
        MapEntry {
            path: path.to_string(),
            lang: Some("rs".to_string()),
            top_symbols: (0..symbol_count).map(|index| format!("symbol_{index:02}")).collect(),
            summary: Some("摘要".repeat(20)),
            references: 0,
            hits: 0,
        }
    }

    /// 100 条长条目在 500 token 预算下不得超支，且必须标记截断。
    #[test]
    fn render_stays_within_budget() {
        let entries: Vec<MapEntry> =
            (0..100).map(|index| sample_entry(&format!("src/module_{index:03}.rs"), 8)).collect();
        let map = render_repo_map(&entries, 500);
        assert!(map.tokens <= 500, "token 数超预算: {}", map.tokens);
        assert!(map.files < entries.len(), "预算不足时应当截断");
        assert!(map.truncated);
        assert!(!map.text.is_empty());
    }

    /// 同分按路径字典序，且重复渲染结果完全一致。
    #[test]
    fn render_is_stable_and_path_ordered_on_ties() {
        let entries = vec![sample_entry("b/x.rs", 2), sample_entry("a/x.rs", 2)];
        let first = render_repo_map(&entries, REPO_MAP_DEFAULT_TOKENS);
        let second = render_repo_map(&entries, REPO_MAP_DEFAULT_TOKENS);
        assert_eq!(first, second, "同一输入必须渲染出同一张图");
        let a = first.text.find("a/x.rs").expect("包含 a/x.rs");
        let b = first.text.find("b/x.rs").expect("包含 b/x.rs");
        assert!(a < b, "同分时 a/x.rs 应排在 b/x.rs 前面");
    }

    /// 空输入渲染为空串，且不算截断。
    #[test]
    fn render_empty_input_is_empty_map() {
        let map = render_repo_map(&[], REPO_MAP_DEFAULT_TOKENS);
        assert!(map.text.is_empty());
        assert_eq!(map.tokens, 0);
        assert_eq!(map.files, 0);
        assert!(!map.truncated);
    }

    /// 预算为 0 时一条都不收，但明确标记截断。
    #[test]
    fn render_zero_budget_drops_everything() {
        let map = render_repo_map(&[sample_entry("a.rs", 1)], 0);
        assert_eq!(map.files, 0);
        assert!(map.truncated);
    }

    /// 单文件符号数受上限约束，重复名只保留第一次。
    #[test]
    fn top_symbols_are_capped_and_deduped() {
        let mut symbols: Vec<String> = Vec::new();
        for index in 0..20 {
            push_top_symbol(&mut symbols, &format!("symbol_{index:02}"));
        }
        push_top_symbol(&mut symbols, "symbol_00");
        assert_eq!(symbols.len(), REPO_MAP_MAX_SYMBOLS_PER_FILE);
        assert_eq!(symbols[0], "symbol_00");
    }

    /// 注释块提取：跳过 shebang/空行，遇代码即停，摘要截断到上限。
    #[test]
    fn summary_takes_first_comment_block() {
        let head = vec![
            "#!/usr/bin/env bash".to_string(),
            String::new(),
            "# 第一行".to_string(),
            "# 第二行".to_string(),
            "echo done".to_string(),
            "# 不该被收进摘要".to_string(),
        ];
        assert_eq!(summarize_comment_block(&head).as_deref(), Some("第一行 第二行"));

        let long = vec![format!("// {}", "长".repeat(REPO_MAP_SUMMARY_MAX_CHARS * 2))];
        let summary = summarize_comment_block(&long).expect("有注释");
        assert_eq!(summary.chars().count(), REPO_MAP_SUMMARY_MAX_CHARS);
    }

    /// 无注释文件的摘要为空；读不存在的文件也不报错。
    #[tokio::test]
    async fn summary_is_none_without_comments_or_file() {
        assert!(summarize_comment_block(&["fn main() {}".to_string()]).is_none());
        let missing = Path::new("definitely-not-here").join("missing.rs");
        assert!(read_head_summary(&missing).await.is_none());
    }

    /// 端到端：真实索引两个文件后，repo map 带路径、符号与注释摘要。
    #[tokio::test]
    async fn build_repo_map_reads_indexed_symbols_and_summaries() {
        let root = tempfile::tempdir().expect("临时源码目录");
        let source_dir = root.path().join("src");
        std::fs::create_dir_all(&source_dir).expect("建 src");
        std::fs::write(
            source_dir.join("a.rs"),
            "//! 模块说明\n//! 第二行\npub fn alpha() {\n    let _ = 1;\n}\n",
        )
        .expect("写 a.rs");
        std::fs::write(source_dir.join("b.rs"), "/// 结构说明\npub struct Beta;\n")
            .expect("写 b.rs");

        let db_dir = tempfile::tempdir().expect("临时库目录");
        let store = KnowledgeStore::open(db_dir.path().join("knowledge.db")).await.expect("打开库");
        let plan =
            scan_source(store.pool(), "repo:test", root.path(), Some("rev1")).await.expect("扫描");
        index_source(&store, &plan).await.expect("索引");

        let map = build_repo_map(store.pool(), "repo:test", REPO_MAP_DEFAULT_TOKENS)
            .await
            .expect("生成 repo map");
        assert_eq!(map.files, 2, "两个文件都应出现在图里");
        assert!(!map.truncated);
        for expected in ["src/a.rs", "alpha", "模块说明", "src/b.rs", "Beta", "结构说明"] {
            assert!(map.text.contains(expected), "repo map 缺少 {expected}:\n{}", map.text);
        }
    }

    /// 不存在的来源返回空图，而不是报错。
    #[tokio::test]
    async fn build_repo_map_unknown_source_is_empty() {
        let store = KnowledgeStore::open(
            tempfile::tempdir().expect("临时库目录").path().join("knowledge.db"),
        )
        .await
        .expect("打开库");
        let map = build_repo_map(store.pool(), "repo:missing", REPO_MAP_DEFAULT_TOKENS)
            .await
            .expect("空来源也应成功");
        assert!(map.text.is_empty());
        assert_eq!(map.files, 0);
    }
}
