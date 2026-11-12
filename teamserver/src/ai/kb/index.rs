//! 仓库扫描、增量判定与切片入库。
//!
//! 流程分三步，任何一步都可单独调用：
//! 1. [`scan_source`] 只读文件系统与库里的旧记录，产出 [`ScanPlan`]（不写库）；
//! 2. [`index_source`] 按计划写库，单文件失败隔离，不阻断其余文件；
//! 3. [`super::status::knowledge_status`] 读回状态供 UI/工具展示。
//!
//! 增量判定依据 `docs/AI-KNOWLEDGE-PLAN.md` §5.4：`revision` 变化时先用
//! `git diff --name-status` 加未跟踪清单收窄候选面，git 明确没动过的文件直接
//! 沿用旧哈希；其余文件先比 `mtime + 字节数`，相同即视为未变（省掉哈希与读盘），
//! 不同再算 `sha256` 与库里 `content_hash` 比较，最终得出 新增 / 更新 / 未变 / 删除。
//! 非 git 目录或 git 命令失败退回纯 `mtime + 字节数 + 哈希`。切片首版统一走
//! 60 行窗口 + 10 行重叠，符号级切片留给后续迭代。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::UNIX_EPOCH;

use sha2::{Digest, Sha256};
use sqlx::SqlitePool;

use super::schema::KnowledgeError;
use super::store::KnowledgeStore;
use super::symbols::extract_symbols;

/// 单文件上限：超过 2MB 的文本不索引（生成的锁文件、压缩产物通常无检索价值）。
pub const KNOWLEDGE_MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
/// 单来源总字节上限：2GB 文本；超出后停止收录并记入跳过清单。
pub const KNOWLEDGE_MAX_SOURCE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// 单个切片的行数上限。
pub const KNOWLEDGE_CHUNK_LINES: usize = 60;
/// 相邻切片的重叠行数；保证跨窗口的函数/段落至少在一个切片里完整出现。
pub const KNOWLEDGE_CHUNK_OVERLAP_LINES: usize = 10;
/// token 估算除数：中文约 1.5 字符/token，英文约 4 字符/token，取保守的 4。
pub const KNOWLEDGE_TOKEN_CHARS_PER_TOKEN: usize = 4;
/// 首版全部切片都标 `window`；符号切片上线后新增 `symbol` 取值。
pub const KNOWLEDGE_CHUNK_KIND_WINDOW: &str = "window";
/// 来源状态：正在索引。
pub const KNOWLEDGE_STATUS_INDEXING: &str = "indexing";
/// 来源状态：索引完成且无失败。
pub const KNOWLEDGE_STATUS_READY: &str = "ready";
/// 来源状态：索引完成但有文件失败（其余文件仍可用）。
pub const KNOWLEDGE_STATUS_FAILED: &str = "failed";

/// 允许索引的扩展名；比较时统一转小写。
pub const KNOWLEDGE_INDEXABLE_EXTENSIONS: &[&str] =
    &["rs", "ts", "tsx", "js", "py", "go", "sql", "toml", "yaml", "json", "md"];
/// 默认忽略的目录名（任一层级命中即整棵跳过）。
pub const KNOWLEDGE_IGNORED_DIRECTORIES: &[&str] =
    &["target", "node_modules", ".git", "dist", "logs"];

/// 仓库根目录下复用的忽略规则文件名。
pub const KNOWLEDGE_GITIGNORE_FILE: &str = ".gitignore";

/// 从 `.gitignore` 解析出的简化忽略规则。
///
/// 首版只认三类写法：目录/文件名、`*.扩展名`、根相对路径。不支持 `!` 取反、
/// `**` 通配和字符类：命中这些写法时整行丢弃，宁可多收也不误删。
/// 只读仓库根目录一份，不递归子目录里的 `.gitignore`。
#[derive(Debug, Default, Clone)]
pub struct IgnoreRules {
    /// 任意层级按名字匹配的目录或文件（已转小写）。
    names: BTreeSet<String>,
    /// 按扩展名匹配（`*.log` 形式，已转小写且不含点）。
    extensions: BTreeSet<String>,
    /// 按根相对路径匹配的文件或目录（已转小写、`/` 分隔、无前导斜杠）。
    paths: BTreeSet<String>,
}

impl IgnoreRules {
    /// 目录是否按名字命中（任意层级）。锚定路径由 [`Self::is_ignored_path`] 负责。
    pub fn is_ignored_dir(&self, name: &str) -> bool {
        self.names.contains(&name.to_ascii_lowercase())
    }

    /// 根相对路径是否命中忽略规则：锚定路径、文件名、扩展名三类任一命中即为真。
    pub fn is_ignored_path(&self, relative: &str) -> bool {
        let normalized = relative.replace('\\', "/");
        let normalized = normalized.trim_start_matches('/').to_ascii_lowercase();
        if normalized.is_empty() {
            return false;
        }
        // 锚定路径：自身命中，或位于被忽略目录之下。
        if self.paths.contains(&normalized)
            || self
                .paths
                .iter()
                .any(|rule| normalized.strip_prefix(rule).is_some_and(|rest| rest.starts_with('/')))
        {
            return true;
        }
        // 裸名字对任意层级都生效：目录段命中就整条路径忽略，文件名命中同理。
        if normalized.split('/').any(|segment| self.names.contains(segment)) {
            return true;
        }
        match normalized.rsplit_once('.') {
            // 文件名本身不能算扩展名（例如无点的 `build`），用非空 stem 兜住。
            Some((stem, extension)) if !stem.is_empty() => self.extensions.contains(extension),
            _ => false,
        }
    }
}

/// 读取根目录 `.gitignore`；文件不存在或读不出来就返回空规则，索引照常进行。
pub fn load_gitignore(root: &Path) -> IgnoreRules {
    let mut rules = IgnoreRules::default();
    let Ok(content) = std::fs::read_to_string(root.join(KNOWLEDGE_GITIGNORE_FILE)) else {
        return rules;
    };
    for raw in content.lines() {
        // BOM 与行尾空白一并清掉；空行和注释直接跳过。
        let line = raw.trim().trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with('#') || line.starts_with('!') {
            continue;
        }
        // `dir/**` 退化成 `dir`；其余含 `**` 的写法不支持，整行丢弃。
        let line = line.strip_suffix("/**").unwrap_or(line);
        if line.contains("**") {
            continue;
        }
        // 前导斜杠表示只锚定仓库根，去掉斜杠后必须记住这个语义。
        let anchored = line.starts_with('/');
        let line = line.trim_start_matches('/');
        if line.is_empty() {
            continue;
        }
        if let Some(extension) = line.strip_prefix("*.") {
            rules.extensions.insert(extension.to_ascii_lowercase());
        } else if let Some(directory) = line.strip_suffix('/') {
            // 带层级的目录写法按根相对路径处理，裸目录名按任意层级名字处理。
            if anchored || directory.contains('/') {
                rules.paths.insert(directory.to_ascii_lowercase());
            } else {
                rules.names.insert(directory.to_ascii_lowercase());
            }
        } else if anchored || line.contains('/') {
            rules.paths.insert(line.to_ascii_lowercase());
        } else {
            rules.names.insert(line.to_ascii_lowercase());
        }
    }
    rules
}

/// 相对上一版索引后改动过的文件清单（含未提交的工作区修改）；删除项仍由磁盘遍历判定。
///
/// 比对基准是工作区而不是 `HEAD`：索引收录的是磁盘内容，未提交的改动也必须算变化。
/// 重命名按「删除 + 新增」处理（`--no-renames`），与 `docs/AI-KNOWLEDGE-PLAN.md` §5.4 一致。
/// 命令失败（非 git 目录、浅克隆缺旧 commit 等）返回 `None`，调用方退回全量
/// `mtime + 字节数 + 哈希` 判定，只记一条 warn，不阻断索引。
fn git_touched_paths(root: &Path, from: &str) -> Option<BTreeSet<String>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["diff", "--name-status", "-z", "--no-renames", "--relative", from])
        .output()
        .ok()?;
    if !output.status.success() {
        tracing::warn!(from, "git 增量比对失败，退回 mtime+哈希判定");
        return None;
    }
    let mut touched = parse_name_status(&output.stdout);
    // 未跟踪文件不会出现在 `git diff` 里，但同样可能被改过：一律并入
    // 「必须重算哈希」名单，避免把改过的未跟踪文件误判成未变化。
    if let Ok(listing) = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "--others", "--exclude-standard", "-z"])
        .output()
        && listing.status.success()
    {
        for path in listing.stdout.split(|byte| *byte == 0).filter(|part| !part.is_empty()) {
            touched.insert(String::from_utf8_lossy(path).replace('\\', "/"));
        }
    }
    Some(touched)
}

/// 解析 `git diff --name-status -z` 的输出：`状态\0路径\0` 成对出现，只收新增/修改。
fn parse_name_status(raw: &[u8]) -> BTreeSet<String> {
    let mut touched = BTreeSet::new();
    let mut parts = raw.split(|byte| *byte == 0).filter(|part| !part.is_empty());
    while let (Some(status), Some(path)) = (parts.next(), parts.next()) {
        // D 是删除，交给磁盘遍历处理；A/M/T 等都要重新读内容。
        if status.first() == Some(&b'D') {
            continue;
        }
        touched.insert(String::from_utf8_lossy(path).replace('\\', "/"));
    }
    touched
}

/// 文件相对上一次索引的变化类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    /// 库里没有该路径：首次收录。
    Added,
    /// 路径已存在但内容哈希变化：重切片并替换旧行。
    Updated,
    /// `mtime + 字节数 + 哈希` 全部一致：本次不读正文、不写库。
    Unchanged,
    /// 库里有、磁盘上已消失：删除文档（级联删切片与符号）。
    Deleted,
}

/// 计划中的一个文件动作；`Deleted` 的正文相关字段为空。
#[derive(Debug, Clone)]
pub struct FileChange {
    /// 相对仓库根的路径，统一用 `/` 分隔（跨平台入库一致）。
    pub path: String,
    /// 变化类型。
    pub kind: ChangeKind,
    /// 语言标识（rust/typescript/...）；未知扩展名为 `None`。
    pub lang: Option<String>,
    /// 文件字节数；删除项为 0。
    pub bytes: u64,
    /// 修改时间（Unix 秒）；删除项为 0。
    pub mtime: i64,
    /// 内容 sha256 十六进制；删除项为空串。
    pub content_hash: String,
}

/// 被跳过的条目及原因（用于向用户解释“为什么这个文件没进索引”）。
#[derive(Debug, Clone)]
pub struct SkippedEntry {
    /// 相对路径。
    pub path: String,
    /// 机器可读的原因：ignored-directory / gitignore / extension / too-large / symlink / source-budget。
    pub reason: &'static str,
}

/// 索引过程中单个文件的失败记录；会落库以便跨重启保留。
#[derive(Debug, Clone)]
pub struct IndexFailure {
    /// 相对路径。
    pub path: String,
    /// 失败阶段：scan / read / decode / store。
    pub stage: &'static str,
    /// 错误文本（不含文件内容）。
    pub message: String,
}

/// 一次扫描的完整计划；不写库，可重复执行。
#[derive(Debug, Clone)]
pub struct ScanPlan {
    /// 来源标识，如 `repo:smartlink`。
    pub source_id: String,
    /// 来源类型：repo / doc / memory / remote-fs。
    pub kind: String,
    /// 扫描根目录（绝对路径）。
    pub root: PathBuf,
    /// 本次识别到的版本号（git commit）；非 git 目录为 `None`。
    pub revision: Option<String>,
    /// 文件动作，按路径升序。
    pub changes: Vec<FileChange>,
    /// 被跳过的条目。
    pub skipped: Vec<SkippedEntry>,
    /// 扫描阶段已出现的失败（读元数据、读文件等）。
    pub failures: Vec<IndexFailure>,
}

/// 一次入库的统计结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexSummary {
    /// 新增文档数。
    pub added: usize,
    /// 更新文档数。
    pub updated: usize,
    /// 未变文档数。
    pub unchanged: usize,
    /// 删除文档数。
    pub deleted: usize,
    /// 写入的切片总数。
    pub chunks: usize,
    /// 失败文件数。
    pub failures: usize,
}

/// 根据来源 id 推导来源类型；未知前缀按文档库处理。
pub fn source_kind(source_id: &str) -> &'static str {
    match source_id.split(':').next().unwrap_or(source_id) {
        "repo" => "repo",
        "kb" => "doc",
        "mem" => "memory",
        "remote-fs" => "remote-fs",
        _ => "doc",
    }
}

/// 扫描来源目录并比对库内旧记录；不写库。
///
/// 耗时的文件遍历与哈希放进 `spawn_blocking`，避免阻塞 Tokio 工作线程。
pub async fn scan_source(
    pool: &SqlitePool,
    source_id: &str,
    root: impl AsRef<Path>,
    revision: Option<&str>,
) -> Result<ScanPlan, KnowledgeError> {
    let root = root.as_ref().to_path_buf();
    let previous = load_previous(pool, source_id).await?;
    // 关闭闭包前留一份旧路径集合：闭包会拿走整个 previous 做增量比对。
    let known_paths: BTreeSet<String> = previous.keys().cloned().collect();
    let revision = revision.map(str::to_string).or_else(|| detect_git_revision(&root));
    // 库里上一版 revision：存在且与当前不同才值得起 git 子进程；否则走原有 stat 快路径。
    let previous_revision: Option<String> =
        sqlx::query_scalar("SELECT revision FROM kb_source WHERE id = ?")
            .bind(source_id)
            .fetch_optional(pool)
            .await?
            .flatten();
    let scan_root = root.clone();
    // 忽略规则在扫描前一次性读入，闭包里只做内存匹配。
    let ignore = load_gitignore(&root);
    let target_revision = revision.clone();
    let scanned = tokio::task::spawn_blocking(move || {
        let delta = match (previous_revision.as_deref(), target_revision.as_deref()) {
            (Some(from), Some(to)) if from != to => git_touched_paths(&scan_root, from),
            _ => None,
        };
        walk_tree(&scan_root, &previous, &ignore, delta.as_ref())
    })
    .await
    .map_err(|error| KnowledgeError::Schema(format!("扫描任务异常: {error}")))?;
    let WalkOutput { changes, skipped, failures, seen } = scanned;
    let mut changes = changes;
    for path in &known_paths {
        if !seen.contains(path) {
            changes.push(FileChange {
                path: path.clone(),
                kind: ChangeKind::Deleted,
                lang: None,
                bytes: 0,
                mtime: 0,
                content_hash: String::new(),
            });
        }
    }
    changes.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(ScanPlan {
        source_id: source_id.to_string(),
        kind: source_kind(source_id).to_string(),
        root,
        revision,
        changes,
        skipped,
        failures,
    })
}

/// 按计划写库。返回统计；单文件失败写入 `kb_index_failure` 后继续。
pub async fn index_source(
    store: &KnowledgeStore,
    plan: &ScanPlan,
) -> Result<IndexSummary, KnowledgeError> {
    let pool = store.pool();
    let now = unix_now();
    upsert_source(pool, plan, now, KNOWLEDGE_STATUS_INDEXING).await?;
    // 上一轮的失败清单先清空：本轮结束后的清单才是“当前状态”。
    sqlx::query("DELETE FROM kb_index_failure WHERE source_id = ?")
        .bind(&plan.source_id)
        .execute(pool)
        .await?;

    let mut summary = IndexSummary::default();
    let mut memory_failures: Vec<IndexFailure> = plan.failures.clone();
    for change in &plan.changes {
        match change.kind {
            ChangeKind::Unchanged => summary.unchanged += 1,
            ChangeKind::Deleted => {
                sqlx::query("DELETE FROM kb_document WHERE source_id = ? AND path = ?")
                    .bind(&plan.source_id)
                    .bind(&change.path)
                    .execute(pool)
                    .await?;
                summary.deleted += 1;
            }
            ChangeKind::Added | ChangeKind::Updated => {
                match store_file(store, plan, change).await {
                    Ok(chunks) => {
                        summary.chunks += chunks;
                        if change.kind == ChangeKind::Added {
                            summary.added += 1;
                        } else {
                            summary.updated += 1;
                        }
                    }
                    Err(failure) => {
                        tracing::warn!(
                            source = %plan.source_id,
                            path = %failure.path,
                            stage = failure.stage,
                            "知识库索引单文件失败: {}",
                            failure.message
                        );
                        memory_failures.push(failure);
                    }
                }
            }
        }
    }

    for failure in &memory_failures {
        sqlx::query(
            "INSERT INTO kb_index_failure (source_id, path, stage, message, at) VALUES (?, ?, ?, ?, ?)",
        )
        .bind(&plan.source_id)
        .bind(&failure.path)
        .bind(failure.stage)
        .bind(&failure.message)
        .bind(now)
        .execute(pool)
        .await?;
    }
    summary.failures = memory_failures.len();
    let status =
        if memory_failures.is_empty() { KNOWLEDGE_STATUS_READY } else { KNOWLEDGE_STATUS_FAILED };
    upsert_source(pool, plan, now, status).await?;
    tracing::info!(
        source = %plan.source_id,
        added = summary.added,
        updated = summary.updated,
        unchanged = summary.unchanged,
        deleted = summary.deleted,
        chunks = summary.chunks,
        failures = summary.failures,
        "知识库索引完成"
    );
    Ok(summary)
}

/// 读库中该来源的旧文档索引，按相对路径索引。
async fn load_previous(
    pool: &SqlitePool,
    source_id: &str,
) -> Result<BTreeMap<String, PreviousDocument>, KnowledgeError> {
    let rows: Vec<(String, String, i64, i64)> = sqlx::query_as(
        "SELECT path, content_hash, mtime, bytes FROM kb_document WHERE source_id = ?",
    )
    .bind(source_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(path, hash, mtime, bytes)| (path, PreviousDocument { hash, mtime, bytes }))
        .collect())
}

/// 旧文档的关键字段，用于增量判定。
#[derive(Debug, Clone)]
struct PreviousDocument {
    /// 上次入库时的内容 sha256。
    hash: String,
    /// 上次入库时的修改时间（Unix 秒）。
    mtime: i64,
    /// 上次入库时的字节数。
    bytes: i64,
}

/// 写单个文件：先删旧文档（级联清理切片/FTS），再插文档与切片。
///
/// 整个替换在一个事务里完成；任何一步失败都回滚，旧索引保持可见。
async fn store_file(
    store: &KnowledgeStore,
    plan: &ScanPlan,
    change: &FileChange,
) -> Result<usize, IndexFailure> {
    let absolute = plan.root.join(&change.path);
    let bytes = tokio::fs::read(&absolute).await.map_err(|error| IndexFailure {
        path: change.path.clone(),
        stage: "read",
        message: error.to_string(),
    })?;
    let text = String::from_utf8_lossy(&bytes);
    let chunks = split_into_chunks(&text);
    // 符号表与切片同事务写入；文档开头已 DELETE，旧符号随级联一并清除。
    let symbols = extract_symbols(&text, change.lang.as_deref());
    let document_id = uuid::Uuid::new_v4().to_string();
    let mut tx = store.pool().begin().await.map_err(|error| IndexFailure {
        path: change.path.clone(),
        stage: "store",
        message: error.to_string(),
    })?;
    sqlx::query("DELETE FROM kb_document WHERE source_id = ? AND path = ?")
        .bind(&plan.source_id)
        .bind(&change.path)
        .execute(&mut *tx)
        .await
        .map_err(|error| IndexFailure {
            path: change.path.clone(),
            stage: "store",
            message: error.to_string(),
        })?;
    sqlx::query(
        "INSERT INTO kb_document (id, source_id, path, lang, content_hash, mtime, bytes) \
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&document_id)
    .bind(&plan.source_id)
    .bind(&change.path)
    .bind(&change.lang)
    .bind(&change.content_hash)
    .bind(change.mtime)
    .bind(change.bytes as i64)
    .execute(&mut *tx)
    .await
    .map_err(|error| IndexFailure {
        path: change.path.clone(),
        stage: "store",
        message: error.to_string(),
    })?;
    for (ordinal, chunk) in chunks.iter().enumerate() {
        sqlx::query(
            "INSERT INTO kb_chunk (id, document_id, ordinal, kind, symbol, start_line, end_line, text, tokens) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(&document_id)
        .bind(ordinal as i64)
        .bind(KNOWLEDGE_CHUNK_KIND_WINDOW)
        .bind(Option::<String>::None)
        .bind(chunk.start_line as i64)
        .bind(chunk.end_line as i64)
        .bind(&chunk.text)
        .bind(chunk.tokens as i64)
        .execute(&mut *tx)
        .await
        .map_err(|error| IndexFailure {
            path: change.path.clone(),
            stage: "store",
            message: error.to_string(),
        })?;
    }
    // 符号记录供「按符号定位文件:行号」与 repo map 使用；解析失败只会少报。
    for symbol in &symbols {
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
        .await
        .map_err(|error| IndexFailure {
            path: change.path.clone(),
            stage: "store",
            message: error.to_string(),
        })?;
    }
    tx.commit().await.map_err(|error| IndexFailure {
        path: change.path.clone(),
        stage: "store",
        message: error.to_string(),
    })?;
    Ok(chunks.len())
}

/// 一条切片；行号 1 起算，闭区间。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TextChunk {
    /// 起始行（含）。
    pub(crate) start_line: usize,
    /// 结束行（含）。
    pub(crate) end_line: usize,
    /// 切片正文（保留换行）。
    pub(crate) text: String,
    /// 估算 token 数。
    pub(crate) tokens: usize,
}

/// 按 60 行窗口 + 10 行重叠切分；空文本不产生切片。
pub(crate) fn split_into_chunks(text: &str) -> Vec<TextChunk> {
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return Vec::new();
    }
    let step = KNOWLEDGE_CHUNK_LINES.saturating_sub(KNOWLEDGE_CHUNK_OVERLAP_LINES).max(1);
    let mut chunks = Vec::new();
    let mut start = 0usize;
    while start < lines.len() {
        let end = (start + KNOWLEDGE_CHUNK_LINES).min(lines.len());
        let body = lines[start..end].join("\n");
        let tokens = body.chars().count().div_ceil(KNOWLEDGE_TOKEN_CHARS_PER_TOKEN).max(1);
        chunks.push(TextChunk { start_line: start + 1, end_line: end, text: body, tokens });
        if end == lines.len() {
            break;
        }
        start += step;
    }
    chunks
}

/// 扫描输出：文件动作、跳过项、失败项，以及磁盘上实际看到的路径集合。
struct WalkOutput {
    /// 判定后的新增/更新/未变动作（删除项由调用方补）。
    changes: Vec<FileChange>,
    /// 跳过清单。
    skipped: Vec<SkippedEntry>,
    /// 扫描阶段失败。
    failures: Vec<IndexFailure>,
    /// 磁盘上命中的相对路径，用于算出删除项。
    seen: BTreeSet<String>,
}

/// 递归遍历目录；同步实现，由 `spawn_blocking` 调用。
fn walk_tree(
    root: &Path,
    previous: &BTreeMap<String, PreviousDocument>,
    ignore: &IgnoreRules,
    delta: Option<&BTreeSet<String>>,
) -> WalkOutput {
    let mut output = WalkOutput {
        changes: Vec::new(),
        skipped: Vec::new(),
        failures: Vec::new(),
        seen: BTreeSet::new(),
    };
    let mut budget = KNOWLEDGE_MAX_SOURCE_BYTES;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) => {
                output.failures.push(IndexFailure {
                    path: relative_path(root, &dir),
                    stage: "scan",
                    message: error.to_string(),
                });
                continue;
            }
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let rel = relative_path(root, &path);
            let file_type = match entry.file_type() {
                Ok(kind) => kind,
                Err(error) => {
                    output.failures.push(IndexFailure {
                        path: rel,
                        stage: "scan",
                        message: error.to_string(),
                    });
                    continue;
                }
            };
            if file_type.is_symlink() {
                output.skipped.push(SkippedEntry { path: rel, reason: "symlink" });
                continue;
            }
            if file_type.is_dir() {
                let name = entry.file_name().to_string_lossy().to_string();
                if KNOWLEDGE_IGNORED_DIRECTORIES.iter().any(|item| *item == name) {
                    output.skipped.push(SkippedEntry { path: rel, reason: "ignored-directory" });
                } else if ignore.is_ignored_dir(&name) || ignore.is_ignored_path(&rel) {
                    // `.gitignore` 命中的目录整棵跳过，不再逐个子项记录噪音。
                    output.skipped.push(SkippedEntry { path: rel, reason: "gitignore" });
                } else {
                    stack.push(path);
                }
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            let Some(extension) = path.extension().and_then(|value| value.to_str()) else {
                output.skipped.push(SkippedEntry { path: rel, reason: "extension" });
                continue;
            };
            let extension = extension.to_ascii_lowercase();
            if !KNOWLEDGE_INDEXABLE_EXTENSIONS.contains(&extension.as_str()) {
                output.skipped.push(SkippedEntry { path: rel, reason: "extension" });
                continue;
            }
            // 先过扩展名白名单，再由 `.gitignore` 做二次过滤（白名单决定候选面）。
            if ignore.is_ignored_path(&rel) {
                output.skipped.push(SkippedEntry { path: rel, reason: "gitignore" });
                continue;
            }
            let metadata = match entry.metadata() {
                Ok(metadata) => metadata,
                Err(error) => {
                    output.failures.push(IndexFailure {
                        path: rel,
                        stage: "scan",
                        message: error.to_string(),
                    });
                    continue;
                }
            };
            let size = metadata.len();
            if size > KNOWLEDGE_MAX_FILE_BYTES {
                output.skipped.push(SkippedEntry { path: rel, reason: "too-large" });
                continue;
            }
            if size > budget {
                output.skipped.push(SkippedEntry { path: rel, reason: "source-budget" });
                continue;
            }
            budget -= size;
            let mtime = metadata
                .modified()
                .ok()
                .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
                .map(|value| value.as_secs() as i64)
                .unwrap_or(0);
            let previous_entry = previous.get(&rel);
            // git 明确说没动过的老文件：直接沿用旧哈希，省掉一次读盘与 SHA-256。
            if let (Some(touched), Some(old)) = (delta, previous_entry)
                && !touched.contains(&rel)
            {
                output.seen.insert(rel.clone());
                output.changes.push(FileChange {
                    path: rel,
                    kind: ChangeKind::Unchanged,
                    lang: language_of(&extension),
                    bytes: size,
                    mtime,
                    content_hash: old.hash.clone(),
                });
                continue;
            }
            // git 点名改过的文件必须重算哈希：mtime+size 相同并不代表内容没变。
            let forced = delta.is_some_and(|touched| touched.contains(&rel));
            let quick_same = !forced
                && previous_entry.is_some_and(|old| old.mtime == mtime && old.bytes == size as i64);
            let (kind, hash) = if quick_same {
                (
                    ChangeKind::Unchanged,
                    previous_entry.map(|old| old.hash.clone()).unwrap_or_default(),
                )
            } else {
                match std::fs::read(&path) {
                    Ok(content) => {
                        let hash = sha256_hex(&content);
                        let kind = if previous_entry.is_some() {
                            ChangeKind::Updated
                        } else {
                            ChangeKind::Added
                        };
                        // mtime 变了但内容没变：按未变处理，避免无意义重切片。
                        if previous_entry.is_some_and(|old| old.hash == hash) {
                            (ChangeKind::Unchanged, hash)
                        } else {
                            (kind, hash)
                        }
                    }
                    Err(error) => {
                        output.failures.push(IndexFailure {
                            path: rel,
                            stage: "read",
                            message: error.to_string(),
                        });
                        continue;
                    }
                }
            };
            output.seen.insert(rel.clone());
            output.changes.push(FileChange {
                path: rel,
                kind,
                lang: language_of(&extension),
                bytes: size,
                mtime,
                content_hash: hash,
            });
        }
    }
    output
}

/// 相对路径转 `/` 分隔；根目录本身返回空串。
fn relative_path(root: &Path, path: &Path) -> String {
    let relative = path.strip_prefix(root).unwrap_or(path);
    relative.to_string_lossy().replace('\\', "/")
}

/// 扩展名到语言标识；只覆盖白名单里的值。
fn language_of(extension: &str) -> Option<String> {
    let lang = match extension {
        "rs" => "rust",
        "ts" => "typescript",
        "tsx" => "tsx",
        "js" => "javascript",
        "py" => "python",
        "go" => "go",
        "sql" => "sql",
        "toml" => "toml",
        "yaml" => "yaml",
        "json" => "json",
        "md" => "markdown",
        _ => return None,
    };
    Some(lang.to_string())
}

/// sha256 十六进制；与团队库的哈希写法保持一致。
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// 读 git HEAD 得到当前版本；支持 worktree 的 `.git` 文件形式。
fn detect_git_revision(root: &Path) -> Option<String> {
    let git = root.join(".git");
    let git_dir = if git.is_dir() {
        git
    } else if git.is_file() {
        let content = std::fs::read_to_string(&git).ok()?;
        let target = content.trim().strip_prefix("gitdir:")?.trim().to_string();
        let candidate = PathBuf::from(target);
        if candidate.is_absolute() { candidate } else { root.join(candidate) }
    } else {
        return None;
    };
    let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let head = head.trim();
    if let Some(reference) = head.strip_prefix("ref:") {
        let reference = reference.trim();
        std::fs::read_to_string(git_dir.join(reference)).ok().map(|value| value.trim().to_string())
    } else {
        Some(head.to_string())
    }
}

/// 当前 Unix 秒；时间回拨等异常按 0 处理。
pub(crate) fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs() as i64)
        .unwrap_or(0)
}

/// 写来源行（存在则更新）；索引开始与结束各调用一次。
async fn upsert_source(
    pool: &SqlitePool,
    plan: &ScanPlan,
    indexed_at: i64,
    status: &str,
) -> Result<(), KnowledgeError> {
    sqlx::query(
        "INSERT INTO kb_source (id, kind, root, revision, indexed_at, status) VALUES (?, ?, ?, ?, ?, ?) \
         ON CONFLICT(id) DO UPDATE SET kind = excluded.kind, root = excluded.root, \
         revision = excluded.revision, indexed_at = excluded.indexed_at, status = excluded.status",
    )
    .bind(&plan.source_id)
    .bind(&plan.kind)
    .bind(plan.root.to_string_lossy().to_string())
    .bind(&plan.revision)
    .bind(indexed_at)
    .bind(status)
    .execute(pool)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 建一个临时库并把来源登记好。
    async fn store_and_plan(
        source_id: &str,
        root: &Path,
    ) -> (KnowledgeStore, ScanPlan, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("临时目录");
        let db = dir.path().join("knowledge.db");
        let store = KnowledgeStore::open(&db).await.expect("打开知识库");
        let plan = scan_source(store.pool(), source_id, root, None).await.expect("扫描");
        (store, plan, dir)
    }

    /// 写文件并建父目录。
    fn write_file(root: &Path, rel: &str, body: &str) {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("建目录");
        }
        std::fs::write(path, body).expect("写文件");
    }

    /// 增量判定：新增 → 未变 → 更新 → 删除。
    #[tokio::test]
    async fn incremental_classification() {
        let root_dir = tempfile::tempdir().expect("仓库目录");
        let root = root_dir.path();
        write_file(root, "src/a.rs", "fn a() {}\n");
        write_file(root, "src/b.rs", "fn b() {}\n");
        write_file(root, "README.md", "# 标题\n");
        let (store, plan, _dir) = store_and_plan("repo:test", root).await;
        assert_eq!(plan.changes.iter().filter(|item| item.kind == ChangeKind::Added).count(), 3);
        let first = index_source(&store, &plan).await.expect("首次索引");
        assert_eq!(first.added, 3);
        assert_eq!(first.chunks, 3);

        let again = scan_source(store.pool(), "repo:test", root, None).await.expect("再扫");
        assert_eq!(
            again.changes.iter().filter(|item| item.kind == ChangeKind::Unchanged).count(),
            3
        );
        assert_eq!(index_source(&store, &again).await.expect("二次索引").unchanged, 3);

        // 同一秒内改内容：mtime 可能不变，但哈希会变，仍应判定 Updated。
        write_file(root, "src/a.rs", "fn a() { /* 改 */ }\n");
        let changed = scan_source(store.pool(), "repo:test", root, None).await.expect("三扫");
        assert_eq!(
            changed.changes.iter().filter(|item| item.kind == ChangeKind::Updated).count(),
            1
        );
        assert_eq!(index_source(&store, &changed).await.expect("三次索引").updated, 1);

        std::fs::remove_file(root.join("README.md")).expect("删文件");
        let deleted = scan_source(store.pool(), "repo:test", root, None).await.expect("四扫");
        assert_eq!(
            deleted.changes.iter().filter(|item| item.kind == ChangeKind::Deleted).count(),
            1
        );
        assert_eq!(index_source(&store, &deleted).await.expect("四次索引").deleted, 1);
        let documents: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM kb_document WHERE source_id = 'repo:test'")
                .fetch_one(store.pool())
                .await
                .expect("统计文档");
        assert_eq!(documents, 2);
    }

    /// 忽略目录、扩展名与超大文件。
    #[tokio::test]
    async fn ignores_directories_extensions_and_big_files() {
        let root_dir = tempfile::tempdir().expect("仓库目录");
        let root = root_dir.path();
        write_file(root, "src/a.rs", "fn a() {}\n");
        write_file(root, "target/gen.rs", "fn generated() {}\n");
        write_file(root, ".git/config", "[core]\n");
        write_file(root, "bin/tool.exe", "MZ");
        let big = "x".repeat((KNOWLEDGE_MAX_FILE_BYTES as usize) + 1);
        write_file(root, "src/huge.rs", &big);
        let (store, plan, _dir) = store_and_plan("repo:ignores", root).await;
        let paths: Vec<&str> = plan.changes.iter().map(|item| item.path.as_str()).collect();
        assert_eq!(paths, vec!["src/a.rs"]);
        let reasons: Vec<&str> = plan.skipped.iter().map(|item| item.reason).collect();
        assert!(reasons.contains(&"ignored-directory"));
        assert!(reasons.contains(&"extension"));
        assert!(reasons.contains(&"too-large"));
        assert_eq!(index_source(&store, &plan).await.expect("索引").added, 1);
    }

    /// 切片窗口：120 行按 60/50 步长切出 3 片，首尾行号连续可覆盖。
    #[tokio::test]
    async fn chunk_windows_overlap() {
        let text: String = (1..=120).map(|index| format!("line{index}\n")).collect();
        let chunks = split_into_chunks(&text);
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0].start_line, 1);
        assert_eq!(chunks[0].end_line, 60);
        assert_eq!(chunks[1].start_line, 51);
        assert_eq!(chunks[2].end_line, 120);
        assert!(split_into_chunks("").is_empty());
    }

    /// 符号随文档入库；文件更新后旧符号被替换而不是累加。
    #[tokio::test]
    async fn symbols_are_stored_and_replaced() {
        let root_dir = tempfile::tempdir().expect("仓库目录");
        let root = root_dir.path();
        write_file(root, "src/a.rs", "fn alpha() {}\n\nstruct Beta { value: u8 }\n");
        let (store, plan, _dir) = store_and_plan("repo:symbols", root).await;
        index_source(&store, &plan).await.expect("首次索引");
        let first: Vec<(String, String)> = sqlx::query_as(
            "SELECT s.name, s.kind FROM kb_symbol s \
             JOIN kb_document d ON d.id = s.document_id \
             WHERE d.source_id = 'repo:symbols' AND d.path = 'src/a.rs' \
             ORDER BY s.start_line",
        )
        .fetch_all(store.pool())
        .await
        .expect("读符号");
        assert_eq!(
            first,
            vec![("alpha".into(), "function".into()), ("Beta".into(), "struct".into())]
        );

        // 改成只剩一个函数：旧符号必须消失，避免检索命中已不存在的定义。
        write_file(root, "src/a.rs", "fn gamma() {}\n");
        let again = scan_source(store.pool(), "repo:symbols", root, None).await.expect("再扫");
        index_source(&store, &again).await.expect("二次索引");
        let second: Vec<String> = sqlx::query_scalar(
            "SELECT s.name FROM kb_symbol s \
             JOIN kb_document d ON d.id = s.document_id \
             WHERE d.source_id = 'repo:symbols' AND d.path = 'src/a.rs'",
        )
        .fetch_all(store.pool())
        .await
        .expect("读符号");
        assert_eq!(second, vec!["gamma".to_string()]);
    }
    /// 单文件读失败不阻断其余文件，失败清单落库且状态为 failed。
    #[tokio::test]
    async fn failure_is_isolated() {
        let root_dir = tempfile::tempdir().expect("仓库目录");
        let root = root_dir.path();
        write_file(root, "a.rs", "fn a() {}\n");
        write_file(root, "b.rs", "fn b() {}\n");
        let (store, plan, _dir) = store_and_plan("repo:partial", root).await;
        // 扫描后删除文件，模拟索引阶段读取失败。
        std::fs::remove_file(root.join("a.rs")).expect("删文件");
        let summary = index_source(&store, &plan).await.expect("索引");
        assert_eq!(summary.failures, 1);
        assert_eq!(summary.added, 1);
        let failures: Vec<(String, String)> = sqlx::query_as(
            "SELECT path, stage FROM kb_index_failure WHERE source_id = 'repo:partial'",
        )
        .fetch_all(store.pool())
        .await
        .expect("读失败清单");
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].0, "a.rs");
        let status: String =
            sqlx::query_scalar("SELECT status FROM kb_source WHERE id = 'repo:partial'")
                .fetch_one(store.pool())
                .await
                .expect("读状态");
        assert_eq!(status, KNOWLEDGE_STATUS_FAILED);
    }

    /// 入库后 FTS 能命中正文；替换后旧词消失。
    #[tokio::test]
    async fn fts_tracks_chunk_changes() {
        let root_dir = tempfile::tempdir().expect("仓库目录");
        let root = root_dir.path();
        write_file(root, "a.rs", "fn alphaword() {}\n");
        let (store, plan, _dir) = store_and_plan("repo:fts", root).await;
        index_source(&store, &plan).await.expect("索引");
        let hits: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM kb_chunk_fts WHERE kb_chunk_fts MATCH 'alphaword'",
        )
        .fetch_one(store.pool())
        .await
        .expect("FTS 查询");
        assert_eq!(hits, 1);

        write_file(root, "a.rs", "fn betaword() {}\n");
        let changed = scan_source(store.pool(), "repo:fts", root, None).await.expect("再扫");
        index_source(&store, &changed).await.expect("更新索引");
        let old_hits: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM kb_chunk_fts WHERE kb_chunk_fts MATCH 'alphaword'",
        )
        .fetch_one(store.pool())
        .await
        .expect("旧词查询");
        assert_eq!(old_hits, 0);
        let new_hits: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM kb_chunk_fts WHERE kb_chunk_fts MATCH 'betaword'",
        )
        .fetch_one(store.pool())
        .await
        .expect("新词查询");
        assert_eq!(new_hits, 1);
    }

    /// `.gitignore` 四类写法：名字、扩展名、锚定路径、目录前缀；`**` 整行丢弃。
    #[test]
    fn gitignore_rules_match_names_paths_and_extensions() {
        let dir = tempfile::tempdir().expect("规则目录");
        write_file(
            dir.path(),
            ".gitignore",
            "# 注释\n/root-only.rs\nlogs\n*.tmp\ndocs/gen/\n!keep.rs\n**/skip.rs\n",
        );
        let rules = load_gitignore(dir.path());
        assert!(rules.is_ignored_dir("logs"));
        assert!(rules.is_ignored_path("a/logs/b.rs"));
        assert!(rules.is_ignored_path("root-only.rs"));
        // 锚定路径只命中仓库根，嵌在子目录里的同名文件照收。
        assert!(!rules.is_ignored_path("nested/root-only.rs"));
        assert!(rules.is_ignored_path("dump.tmp"));
        assert!(rules.is_ignored_path("docs/gen/a.rs"));
        assert!(!rules.is_ignored_dir("docs"));
        // 不支持的 `**` 与 `!` 写法整行丢弃，不会误伤正常文件。
        assert!(!rules.is_ignored_path("skip.rs"));
        assert!(!rules.is_ignored_path("keep.rs"));
        // 没有 `.gitignore` 时是空规则，索引照常。
        let empty = load_gitignore(&dir.path().join("missing"));
        assert!(!empty.is_ignored_path("a.rs"));
    }

    /// 扫描阶段按 `.gitignore` 跳过命中项，跳过原因写 `gitignore`。
    #[tokio::test]
    async fn scan_source_applies_gitignore() {
        let root_dir = tempfile::tempdir().expect("仓库目录");
        let root = root_dir.path();
        write_file(root, ".gitignore", "*.log\nbuild/\nsecret/keys.rs\n");
        write_file(root, "src/a.rs", "fn a() {}\n");
        write_file(root, "debug.log", "noise\n");
        write_file(root, "build/gen.rs", "fn gen() {}\n");
        write_file(root, "secret/keys.rs", "fn keys() {}\n");
        write_file(root, "src/notes.txt", "txt\n");
        let (_store, plan, _dir) = store_and_plan("repo:ignore", root).await;
        let paths: Vec<&str> = plan.changes.iter().map(|item| item.path.as_str()).collect();
        assert_eq!(paths, vec!["src/a.rs"]);
        let skipped: Vec<(&str, &str)> =
            plan.skipped.iter().map(|item| (item.path.as_str(), item.reason)).collect();
        assert!(skipped.contains(&("build", "gitignore")));
        assert!(skipped.contains(&("secret/keys.rs", "gitignore")));
        // 扩展名白名单先判：非白名单文件仍记 `extension`，不会因为 `.gitignore` 改口。
        assert!(skipped.contains(&("debug.log", "extension")));
        assert!(skipped.contains(&("src/notes.txt", "extension")));
    }

    /// `git diff --name-status -z` 解析：只收新增/修改，删除项留给磁盘遍历。
    #[test]
    fn parses_name_status_output() {
        let touched = parse_name_status(b"A\0src/a.rs\0M\0src/b.rs\0D\0old.rs\0T\0src/c.rs\0");
        let paths: Vec<&str> = touched.iter().map(String::as_str).collect();
        assert_eq!(paths, vec!["src/a.rs", "src/b.rs", "src/c.rs"]);
    }

    /// 非 git 目录：增量比对返回 `None`，扫描照常（revision 为空，走 stat 快路径）。
    #[tokio::test]
    async fn git_delta_falls_back_outside_repository() {
        let root_dir = tempfile::tempdir().expect("仓库目录");
        let root = root_dir.path();
        write_file(root, "src/a.rs", "fn a() {}\n");
        assert!(git_touched_paths(root, "HEAD").is_none());
        let (_store, plan, _dir) = store_and_plan("repo:nogit", root).await;
        assert_eq!(plan.changes.len(), 1);
        assert_eq!(plan.changes[0].kind, ChangeKind::Added);
    }

    /// revision 变化时 git 增量点名改过的文件必须重算哈希：
    /// 即使 `mtime` 与字节数都被做回原值，也不能当成未变。
    #[tokio::test]
    async fn git_delta_forces_hash_for_touched_file() {
        let root_dir = tempfile::tempdir().expect("仓库目录");
        let root = root_dir.path();
        run_git(root, &["init", "--quiet"]);
        write_file(root, "src/a.rs", "fn a() {}\n");
        write_file(root, "src/b.rs", "fn bbb() {}\n");
        run_git(root, &["add", "-A"]);
        run_git(root, &["commit", "--quiet", "-m", "init"]);

        let (store, plan, _dir) = store_and_plan("repo:delta", root).await;
        assert_eq!(plan.changes.iter().filter(|item| item.kind == ChangeKind::Added).count(), 2);
        assert_eq!(index_source(&store, &plan).await.expect("首次索引").added, 2);

        // 等长改写 + 把 mtime 写回原值：stat 快路径会认为「没变」，只有 git 增量能识破。
        let target = root.join("src/b.rs");
        let original_mtime =
            std::fs::metadata(&target).expect("读元数据").modified().expect("mtime");
        write_file(root, "src/b.rs", "fn baz() {}\n");
        // 先让 git 看到新 mtime 并提交：若在提交前把 mtime 写回原值，git 的 stat 缓存
        // 会认为文件未变（等长改写 + 同 mtime），`commit -a` 直接报「nothing to commit」。
        // 提交后再把 mtime 写回原值，才能稳定构造出「stat 快路径失明、只有 git 增量能识破」的场景。
        run_git(root, &["commit", "--quiet", "-am", "tweak"]);
        let handle = std::fs::OpenOptions::new().write(true).open(&target).expect("打开文件");
        handle
            .set_times(std::fs::FileTimes::new().set_modified(original_mtime))
            .expect("写回 mtime");

        let rescanned = scan_source(store.pool(), "repo:delta", root, None).await.expect("再扫");
        let updated: Vec<&str> = rescanned
            .changes
            .iter()
            .filter(|item| item.kind == ChangeKind::Updated)
            .map(|item| item.path.as_str())
            .collect();
        assert_eq!(updated, vec!["src/b.rs"]);
        let unchanged: Vec<&str> = rescanned
            .changes
            .iter()
            .filter(|item| item.kind == ChangeKind::Unchanged)
            .map(|item| item.path.as_str())
            .collect();
        assert_eq!(unchanged, vec!["src/a.rs"]);
        assert_eq!(index_source(&store, &rescanned).await.expect("二次索引").updated, 1);
    }

    /// 跑一条 git 子进程并断言成功；统一固定身份与签名设置，避免受全局配置影响。
    fn run_git(root: &Path, args: &[&str]) {
        let output = Command::new("git")
            .arg("-C")
            .arg(root)
            .args([
                "-c",
                "user.name=kb-test",
                "-c",
                "user.email=kb-test@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .expect("启动 git");
        assert!(
            output.status.success(),
            "git {args:?} 失败: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
