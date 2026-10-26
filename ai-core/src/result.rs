//! 工具结果外置库：大输出落盘、按句柄分页回读、哈希校验与读取审计。
//!
//! 设计见 `docs/AI-OPERATOR-PLAN.md` §8：
//! - 小于内联上限（8 KiB）的结果直接进模型上下文，不落盘；
//! - 超过阈值的结果写入本机结果库，模型只拿到句柄、字节数与 SHA-256；
//! - `result_read` 只接受 `rc://result/<result_id>` 句柄，拒绝任意本地路径；
//! - 每次读取都校验全文 SHA-256，篡改或损坏返回 `RESULT_CORRUPT`；
//! - 原始字节原样保存，不压缩、不脱敏，保证证据保真；脱敏只作用于
//!   模型可见视图，由上层在写盘前决定，本模块绝不改写内容。
//!
//! 存储布局（`<root>` 默认 `<用户数据目录>/red-cell/ai/results`）：
//! - `<root>/<result_id>.bin`：原始字节；
//! - `<root>/<result_id>.json`：元数据（大小、SHA-256、TTL、截断标记）；
//! - `<root>/audit/ai-result-audit-YYYYMMDD.jsonl`：读取审计，不记录正文。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;

use crate::approval::{format_rfc3339, now_unix, random_hex, sha256_hex};
use crate::error::{ErrorCode, ToolError};
use crate::line_range::{self, LineRange};

/// 结果目录覆盖环境变量；测试与隔离环境用它指向临时目录。
pub const ENV_RESULT_DIR: &str = "RC_AI_RESULT_DIR";
/// 结果 TTL 覆盖环境变量，单位秒。
pub const ENV_RESULT_TTL_SECS: &str = "RC_AI_RESULT_TTL_SECS";
/// 句柄前缀；`result_read` 只接受以此开头的字符串。
pub const RESULT_HANDLE_PREFIX: &str = "rc://result/";
/// 内联上限：序列化后的工具数据小于此值直接进模型上下文，不落盘。
pub const INLINE_MAX_BYTES: usize = 8 * 1024;
/// 单页上限：`result_read` 一次最多返回的字节数。
pub const MAX_PAGE_BYTES: u64 = 16 * 1024;
/// 单结果上限：超过则在写盘时截断，避免一次工具调用写爆磁盘。
pub const MAX_RESULT_BYTES: usize = 64 * 1024 * 1024;
/// 默认结果 TTL：24 小时。
pub const DEFAULT_RESULT_TTL_SECS: u64 = 24 * 60 * 60;
/// 结果库默认总配额：1 GiB；超出后按创建时间从最旧开始删除。
pub const RESULT_QUOTA_BYTES: u64 = 1024 * 1024 * 1024;
/// 按行选区读取时，审计行与响应里使用的模式标识。
///
/// 不复用 `ReadMode::Lines`：那个模式是“按字节偏移、对齐到换行”，
/// 与这里的“绝对行号选区”是两套坐标，混用会让审计记录失真。
pub const LINE_SELECTOR_MODE: &str = "line_range";

/// 结果库默认相对路径（位于用户数据目录下）。
const DEFAULT_RESULTS_RELATIVE: &str = "red-cell/ai/results";
/// result_id 随机字节数：24 字节 = 48 位十六进制，碰撞概率可忽略。
const RESULT_ID_RANDOM_BYTES: usize = 24;
/// 读取审计子目录名。
const AUDIT_DIR: &str = "audit";
/// 读取审计文件前缀。
const AUDIT_FILE_PREFIX: &str = "ai-result-audit-";
/// 结果字节文件扩展名。
const RESULT_BIN_EXT: &str = "bin";
/// 结果元数据文件扩展名。
const RESULT_META_EXT: &str = "json";
/// 进程内单调序号：同一秒内写入的多份结果靠它保持“先写先淘汰”。
static RESULT_SEQ: AtomicU64 = AtomicU64::new(0);

/// 分页模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadMode {
    /// 按字节分页：`offset` 与 `limit` 都是字节数，返回窗口会向后对齐到
    /// UTF-8 字符边界（最多多看 3 字节，绝不切坏字符）。
    Bytes,
    /// 按行分页：`offset` 仍是字节偏移，`limit` 仍是字节上限；返回窗口
    /// 会回退到窗口内最后一个换行之后，保证多数页以整行结束。
    /// 单行长度超过 `limit` 时按字节切分，避免一页无界膨胀。
    Lines,
}

impl ReadMode {
    /// 解析 `mode` 参数。未知值直接返回 `INVALID_ARGS`，不做猜测。
    pub fn parse(raw: &str) -> Result<Self, ToolError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "bytes" => Ok(Self::Bytes),
            "lines" => Ok(Self::Lines),
            other => {
                Err(ToolError::invalid_args(format!("mode 只能是 bytes 或 lines，收到 {other}")))
            }
        }
    }

    /// 协议里的字符串形式。
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Bytes => "bytes",
            Self::Lines => "lines",
        }
    }
}

/// 结果元数据；与 `<result_id>.json` 一一对应。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResultMeta {
    /// 结果主键，`res_` + 48 位十六进制。
    pub result_id: String,
    /// 产生该结果的工具名。
    pub tool: String,
    /// 已保存字节的 SHA-256（十六进制小写）。
    pub sha256: String,
    /// 已保存的字节数。
    pub bytes: u64,
    /// 产生工具实际输出的字节数；超过单结果上限时大于 `bytes`。
    pub original_bytes: u64,
    /// 是否因为单结果上限而截断。
    pub truncated: bool,
    /// 写入时间（Unix 秒）。
    pub created_unix: i64,
    /// 进程内单调序号；`created_unix` 相同的同一秒结果用它稳定排序。
    /// 旧文件没有这个字段时按 0 处理，不影响读取与过期判断。
    #[serde(default)]
    pub seq: u64,
    /// 过期时间（Unix 秒）。
    pub expires_unix: i64,
}

/// 一次外置写入的结果。
#[derive(Debug, Clone)]
pub struct StoredResult {
    /// 模型可用的句柄，格式 `rc://result/<result_id>`。
    pub handle: String,
    /// 落盘元数据。
    pub meta: ResultMeta,
    /// 已保存字节的行数（供摘要使用）。
    pub lines: u64,
}

impl StoredResult {
    /// 替换原工具数据的句柄信封：只有摘要、句柄、大小与哈希，没有正文。
    #[must_use]
    pub fn envelope(&self) -> Value {
        json!({
            "summary": format!(
                "{} 输出 {} 字节 / {} 行，已外置；用 result_read 按句柄分页读取",
                self.meta.tool, self.meta.original_bytes, self.lines
            ),
            "result_handle": self.handle,
            "bytes": self.meta.bytes,
            "original_bytes": self.meta.original_bytes,
            "sha256": self.meta.sha256,
            "truncated": self.meta.truncated,
        })
    }
}

/// 一页读取结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultPage {
    /// 本页文本；保证是完整 UTF-8。
    pub content: String,
    /// 本页起始字节偏移。
    pub offset: u64,
    /// 下一页起始偏移；`eof` 为真时等于总长度。
    pub next_offset: u64,
    /// 是否已到结果末尾。
    pub eof: bool,
    /// 结果总字节数。
    pub total_bytes: u64,
    /// 结果全文 SHA-256，便于调用方确认读到的是同一份证据。
    pub sha256: String,
    /// 本页使用的模式。
    pub mode: &'static str,
}

impl ResultPage {
    /// 渲染成工具信封里的 `data`。
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "content": self.content,
            "offset": self.offset,
            "next_offset": self.next_offset,
            "eof": self.eof,
            "total_bytes": self.total_bytes,
            "sha256": self.sha256,
            "mode": self.mode,
        })
    }
}

/// 一次按行选区读取的结果。
///
/// 与 [`ResultPage`] 的区别：这里是**绝对行号**视角，`ranges` 说明实际取到了
/// 哪些行，`total_lines` 与 `truncated` 一起告诉模型“文件还有多长、这只是一页”。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineSelection {
    /// 选中的正文；正常情况下只含整行。
    pub content: String,
    /// 实际返回的连续区间（1 起算，已合并相邻区间）。
    pub ranges: Vec<LineRange>,
    /// 选择器命中的行数（截断前）。
    pub matched_lines: usize,
    /// 实际返回的行数。
    pub returned_lines: usize,
    /// 文件总行数。
    pub total_lines: usize,
    /// 是否被行数或字节上限截断。
    pub truncated: bool,
    /// 下一页的起始行号；只有单区间且被截断时才有值。
    pub next_line: Option<usize>,
    /// 需要额外解释时的一句话，例如“首行超过单页上限”。
    pub note: Option<String>,
    /// 文件总字节数。
    pub total_bytes: u64,
    /// 全文 SHA-256，便于调用方确认读到的是同一份证据。
    pub sha256: String,
}

impl LineSelection {
    /// 渲染成工具信封里的 `data`。
    ///
    /// 可选字段只在有值时出现：客户端不必区分“没有下一页”和“下一页是 0”。
    #[must_use]
    pub fn to_json(&self) -> Value {
        let ranges: Vec<Value> = self
            .ranges
            .iter()
            .map(|range| json!({ "start_line": range.start_line, "end_line": range.end_line }))
            .collect();
        let mut object = json!({
            "content": self.content,
            "ranges": ranges,
            "matched_lines": self.matched_lines,
            "returned_lines": self.returned_lines,
            "total_lines": self.total_lines,
            "truncated": self.truncated,
            "total_bytes": self.total_bytes,
            "sha256": self.sha256,
            "mode": LINE_SELECTOR_MODE,
        });
        if let Some(map) = object.as_object_mut() {
            if let Some(next_line) = self.next_line {
                map.insert("next_line".to_owned(), json!(next_line));
            }
            if let Some(note) = &self.note {
                map.insert("note".to_owned(), Value::String(note.clone()));
            }
        }
        object
    }
}

/// 本机结果库句柄。所有方法都直接读写文件，不持有长期内存状态。
#[derive(Debug, Clone)]
pub struct ResultStore {
    /// 结果库根目录。
    root: PathBuf,
    /// 新结果的存活时间，单位秒。
    ttl_secs: u64,
    /// 总配额，单位字节；超出后按创建时间从最旧开始删除。
    quota_bytes: u64,
}

impl ResultStore {
    /// 用指定根目录创建句柄。不会立即创建目录。
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            ttl_secs: DEFAULT_RESULT_TTL_SECS,
            quota_bytes: RESULT_QUOTA_BYTES,
        }
    }

    /// 覆盖 TTL。传 0 没有实际意义（写完即过期），视为使用默认值。
    #[must_use]
    pub fn with_ttl(mut self, ttl_secs: u64) -> Self {
        self.ttl_secs = if ttl_secs == 0 { DEFAULT_RESULT_TTL_SECS } else { ttl_secs };
        self
    }

    /// 覆盖总配额；主要给测试用，生产走默认 1 GiB。
    #[must_use]
    pub fn with_quota(mut self, quota_bytes: u64) -> Self {
        self.quota_bytes = quota_bytes;
        self
    }

    /// 按环境变量解析根目录与 TTL。
    ///
    /// `RC_AI_RESULT_DIR` 优先；缺省为用户数据目录下的 `red-cell/ai/results`。
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// 从任意“环境变量查询器”构造。
    ///
    /// 单独抽出来是为了让测试能注入变量，而不去改进程环境：
    /// Rust 2024 的 `set_var` 是 unsafe，**测试也不该为此开口子**。
    #[must_use]
    fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        let fallback = default_data_dir().join(DEFAULT_RESULTS_RELATIVE);
        let root = root_from_dir_override(lookup(ENV_RESULT_DIR).as_deref(), fallback);
        let ttl = lookup(ENV_RESULT_TTL_SECS)
            .and_then(|raw| raw.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_RESULT_TTL_SECS);
        Self::new(root).with_ttl(ttl)
    }

    /// 当前结果库根目录。
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 当前 TTL（秒）。
    #[must_use]
    pub const fn ttl_secs(&self) -> u64 {
        self.ttl_secs
    }

    /// 写入一份结果，返回句柄与元数据。
    ///
    /// 超过 [`MAX_RESULT_BYTES`] 的部分被截断并标记 `truncated`：
    /// 结果库不能因为一次异常输出把磁盘写满。截断前的总长度仍记录在
    /// `original_bytes`，摘要里也会显示，避免把截断误当成完整证据。
    pub fn put(&self, tool: &str, bytes: &[u8]) -> Result<StoredResult, ToolError> {
        fs::create_dir_all(&self.root).map_err(|error| {
            ToolError::new(
                ErrorCode::ServerError,
                format!("创建结果库目录 {} 失败：{error}", self.root.display()),
            )
        })?;

        let original_bytes = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        let keep = bytes.len().min(MAX_RESULT_BYTES);
        let kept = &bytes[..keep];
        let truncated = keep < bytes.len();
        let sha256 = sha256_hex(kept);
        let result_id = format!("res_{}", random_hex(RESULT_ID_RANDOM_BYTES));
        let bin_path = self.bin_path(&result_id);
        let meta_path = self.meta_path(&result_id);

        fs::write(&bin_path, kept).map_err(|error| {
            ToolError::new(
                ErrorCode::ServerError,
                format!("写入结果文件 {} 失败：{error}", bin_path.display()),
            )
        })?;

        let now = now_unix();
        let meta = ResultMeta {
            result_id: result_id.clone(),
            tool: tool.to_owned(),
            sha256: sha256.clone(),
            bytes: u64::try_from(kept.len()).unwrap_or(u64::MAX),
            original_bytes,
            truncated,
            created_unix: now,
            seq: RESULT_SEQ.fetch_add(1, Ordering::Relaxed),
            expires_unix: now.saturating_add(i64::try_from(self.ttl_secs).unwrap_or(i64::MAX)),
        };
        let encoded = serde_json::to_vec(&meta).map_err(|error| {
            ToolError::new(ErrorCode::ServerError, format!("序列化结果元数据失败：{error}"))
        })?;
        if let Err(error) = fs::write(&meta_path, encoded) {
            // 元数据是“结果已完整写入”的提交点；写失败时删掉半成品，
            // 避免留下无法通过 result_read 访问的孤儿文件。
            let _ = fs::remove_file(&bin_path);
            return Err(ToolError::new(
                ErrorCode::ServerError,
                format!("写入结果元数据 {} 失败：{error}", meta_path.display()),
            ));
        }

        tracing::info!(
            result_id = %result_id,
            tool,
            bytes = meta.bytes,
            original_bytes = meta.original_bytes,
            truncated,
            "工具结果已外置"
        );
        self.enforce_quota();
        Ok(StoredResult {
            handle: format!("{RESULT_HANDLE_PREFIX}{result_id}"),
            meta,
            lines: count_lines(kept),
        })
    }

    /// 按句柄读取一页。
    ///
    /// 每次读取都重新计算全文 SHA-256，因此篡改、截断、换文件都能被发现；
    /// 代价是每页多一次哈希，单结果上限 64 MiB 时耗时可接受。
    pub fn read(
        &self,
        handle: &str,
        offset: u64,
        limit: u64,
        mode: ReadMode,
        operator: &str,
    ) -> Result<ResultPage, ToolError> {
        if limit == 0 || limit > MAX_PAGE_BYTES {
            return Err(ToolError::invalid_args(format!(
                "limit 必须在 1..={MAX_PAGE_BYTES} 之间，收到 {limit}"
            )));
        }
        let result_id = result_id_from_handle(handle)?;
        let meta = self.load_meta(&result_id)?;
        let data = match self.load_verified(&result_id, &meta) {
            Ok(data) => data,
            Err(error) => {
                // 只有“内容对不上”才算一次被拒绝的读取；文件不存在不必记两条。
                if error.code == ErrorCode::ResultCorrupt {
                    self.write_audit(
                        "result_read_rejected",
                        &meta,
                        operator,
                        offset,
                        0,
                        mode.as_str(),
                        "sha256_mismatch",
                    );
                }
                return Err(error);
            }
        };

        let total = u64::try_from(data.len()).unwrap_or(u64::MAX);
        if offset > total {
            return Err(ToolError::invalid_args(format!(
                "offset {offset} 超过结果长度 {total} 字节"
            )));
        }
        let start = usize::try_from(offset)
            .map_err(|_| ToolError::invalid_args(format!("offset {offset} 超出本机可寻址范围")))?;
        if start < data.len() && is_continuation_byte(data[start]) {
            return Err(ToolError::invalid_args(format!(
                "offset {offset} 不是 UTF-8 字符边界；请使用上一次返回的 next_offset"
            )));
        }

        let end = page_end(&data, start, limit, mode);
        let content = std::str::from_utf8(&data[start..end])
            .map_err(|error| {
                ToolError::new(
                    ErrorCode::ResultCorrupt,
                    format!("结果 {result_id} 不是合法 UTF-8，无法按文本分页：{error}"),
                )
            })?
            .to_owned();

        let page = ResultPage {
            offset,
            next_offset: u64::try_from(end).unwrap_or(total),
            eof: u64::try_from(end).unwrap_or(total) >= total,
            total_bytes: total,
            sha256: meta.sha256.clone(),
            mode: mode.as_str(),
            content,
        };
        let returned = u64::try_from(page.content.len()).unwrap_or(u64::MAX);
        self.write_audit("result_read", &meta, operator, offset, returned, mode.as_str(), "ok");
        Ok(page)
    }

    /// 按行选择器读取结果片段。
    ///
    /// 与 [`ResultStore::read`] 的分工：`read` 用字节游标从头翻到尾；
    /// 本函数用**绝对行号**取片段（`10-20`、`100+20`、多段、`raw`、`conflicts`），
    /// 适合模型已经知道要看哪几行，不必自己测算字节偏移。
    ///
    /// 返回的正文只含整行；连同 `total_lines` 与 `truncated` 一起交给模型，
    /// 避免它把“只返回了一页”误当成“文件就这么长”。
    pub fn read_lines(
        &self,
        handle: &str,
        selector: &str,
        operator: &str,
    ) -> Result<LineSelection, ToolError> {
        let result_id = result_id_from_handle(handle)?;
        let meta = self.load_meta(&result_id)?;
        let data = match self.load_verified(&result_id, &meta) {
            Ok(data) => data,
            Err(error) => {
                if error.code == ErrorCode::ResultCorrupt {
                    self.write_audit(
                        "result_read_rejected",
                        &meta,
                        operator,
                        0,
                        0,
                        LINE_SELECTOR_MODE,
                        "sha256_mismatch",
                    );
                }
                return Err(error);
            }
        };
        let text = std::str::from_utf8(&data).map_err(|error| {
            ToolError::new(
                ErrorCode::ResultCorrupt,
                format!("结果 {result_id} 不是合法 UTF-8，无法按行选择：{error}"),
            )
        })?;
        // 选择器写错是请求的问题，不是结果内容的问题，统一 INVALID_ARGS。
        let parsed = line_range::parse_selector(selector).map_err(|error| {
            ToolError::invalid_args(format!("lines 选择器 {selector:?} 无效：{error}"))
        })?;
        let selected = line_range::apply(text, &parsed, line_range::DEFAULT_MAX_LINES);
        let total_bytes = u64::try_from(data.len()).unwrap_or(u64::MAX);
        let page_limit = usize::try_from(MAX_PAGE_BYTES).unwrap_or(usize::MAX);

        // 16 KiB 是模型上下文里“一页”的既有约定；行数上限挡不住长行，字节上限兜底。
        let mut content = selected.text;
        let mut truncated = selected.truncated;
        let mut note = None;
        if content.len() > page_limit {
            let cut = floor_char_boundary(&content, page_limit);
            match content[..cut].rfind('\n') {
                // 至少有一整行放得下：截到最后一个换行，绝不交出半行。
                Some(position) => {
                    content.truncate(position + 1);
                    truncated = true;
                }
                // 首行本身就超过一页：只能按字符边界切，并明确告诉调用方
                // “这一行没读完”，否则它会把半行当成完整行。
                None => {
                    content.truncate(cut);
                    truncated = true;
                    note = Some(format!(
                        "首行超过单页上限 {MAX_PAGE_BYTES} 字节，已在字符边界截断；这一行请改用 offset/limit 字节分页读完"
                    ));
                }
            }
        }

        let returned_lines = count_selected_lines(&content);
        // 字节截断发生在行数截断之后：`selected.ranges` 描述的是“打算返回的行”，
        // 这里按实际完整返回的行重算，避免模型以为被切掉的部分也已经拿到。
        let ranges = if truncated {
            trim_ranges_to_lines(&selected.ranges, returned_lines)
        } else {
            selected.ranges
        };
        // 多区间被截断时，无法用一个行号表达“接着读哪里”，交给调用方收窄选择器。
        let next_line = if truncated && note.is_none() && ranges.len() == 1 {
            ranges.first().map(|range| range.start_line.saturating_add(returned_lines))
        } else {
            None
        };

        let page = LineSelection {
            content,
            ranges,
            matched_lines: selected.matched_lines,
            returned_lines,
            total_lines: selected.total_lines,
            truncated,
            next_line,
            note,
            total_bytes,
            sha256: meta.sha256.clone(),
        };
        let returned = u64::try_from(page.content.len()).unwrap_or(u64::MAX);
        self.write_audit("result_read", &meta, operator, 0, returned, LINE_SELECTOR_MODE, "ok");
        Ok(page)
    }

    /// 删除所有已过期的结果，返回删除条数。启动时与每小时各调用一次。
    ///
    /// 只删除元数据里 `expires_unix` 已过的结果；解析失败的文件保留并告警，
    /// 不因为一个坏文件把整个库清空。
    pub fn purge_expired(&self) -> usize {
        let now = now_unix();
        let mut removed = 0;
        for meta in self.load_all_meta() {
            if meta.expires_unix > now {
                continue;
            }
            let _ = fs::remove_file(self.bin_path(&meta.result_id));
            let _ = fs::remove_file(self.meta_path(&meta.result_id));
            removed += 1;
        }
        if removed > 0 {
            tracing::info!(removed, "清理过期的工具结果");
        }
        removed
    }

    /// 结果文件路径；只允许内部生成的 id 进入这里。
    fn bin_path(&self, result_id: &str) -> PathBuf {
        self.root.join(format!("{result_id}.{RESULT_BIN_EXT}"))
    }

    /// 元数据文件路径。
    fn meta_path(&self, result_id: &str) -> PathBuf {
        self.root.join(format!("{result_id}.{RESULT_META_EXT}"))
    }

    /// 读取并校验元数据；不存在返回 `NOT_FOUND`，过期返回 `RESULT_EXPIRED`。
    fn load_meta(&self, result_id: &str) -> Result<ResultMeta, ToolError> {
        let path = self.meta_path(result_id);
        let text = fs::read(&path).map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => {
                ToolError::new(ErrorCode::NotFound, format!("结果 {result_id} 不存在或已被清理"))
            }
            _ => ToolError::new(
                ErrorCode::ServerError,
                format!("读取结果元数据 {} 失败：{error}", path.display()),
            ),
        })?;
        let meta: ResultMeta = serde_json::from_slice(&text).map_err(|error| {
            ToolError::new(
                ErrorCode::ServerError,
                format!("结果元数据 {} 无法解析：{error}", path.display()),
            )
        })?;
        if meta.expires_unix <= now_unix() {
            return Err(ToolError::new(
                ErrorCode::ResultExpired,
                format!(
                    "结果 {result_id} 已于 {} 过期，无法再读取",
                    format_rfc3339(meta.expires_unix)
                ),
            ));
        }
        Ok(meta)
    }

    /// 扫描全部元数据；坏文件跳过并告警。
    fn load_all_meta(&self) -> Vec<ResultMeta> {
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
            Err(error) => {
                tracing::warn!(path = %self.root.display(), %error, "读取结果库目录失败");
                return Vec::new();
            }
        };
        let mut metas = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some(RESULT_META_EXT) {
                continue;
            }
            match fs::read(&path).map_err(|error| error.to_string()).and_then(|text| {
                serde_json::from_slice::<ResultMeta>(&text).map_err(|error| error.to_string())
            }) {
                Ok(meta) => metas.push(meta),
                Err(error) => {
                    tracing::warn!(path = %path.display(), error, "跳过无法解析的结果元数据");
                }
            }
        }
        metas
    }

    /// 超出总配额时按创建时间从最旧开始删除，直到回到配额以内。
    fn enforce_quota(&self) {
        let mut metas = self.load_all_meta();
        let mut total: u64 = metas.iter().map(|meta| meta.bytes).sum();
        if total <= self.quota_bytes {
            return;
        }
        // 先按写入秒，再按进程内序号；同一秒内也能保持“先写先淘汰”的确定性。
        metas.sort_by(|left, right| {
            left.created_unix
                .cmp(&right.created_unix)
                .then_with(|| left.seq.cmp(&right.seq))
                .then_with(|| left.result_id.cmp(&right.result_id))
        });
        let mut removed = 0;
        for meta in metas {
            if total <= self.quota_bytes {
                break;
            }
            let _ = fs::remove_file(self.bin_path(&meta.result_id));
            let _ = fs::remove_file(self.meta_path(&meta.result_id));
            total = total.saturating_sub(meta.bytes);
            removed += 1;
        }
        tracing::warn!(
            removed,
            remaining_bytes = total,
            quota_bytes = self.quota_bytes,
            "结果库超出配额，已按最旧优先删除"
        );
    }

    /// 写读取审计。审计失败只告警，不影响读取本身。
    #[allow(clippy::too_many_arguments)]
    fn write_audit(
        &self,
        event: &str,
        meta: &ResultMeta,
        operator: &str,
        offset: u64,
        bytes_returned: u64,
        mode: &str,
        decision: &str,
    ) {
        let dir = self.root.join(AUDIT_DIR);
        if let Err(error) = fs::create_dir_all(&dir) {
            tracing::warn!(path = %dir.display(), %error, "创建结果读取审计目录失败");
            return;
        }
        let path = dir.join(format!("{AUDIT_FILE_PREFIX}{}.jsonl", audit_date(now_unix())));
        let row = json!({
            "ts": format_rfc3339(now_unix()),
            "event": event,
            "result_id": meta.result_id,
            "tool": meta.tool,
            "operator": operator,
            "offset": offset,
            "bytes_returned": bytes_returned,
            "mode": mode,
            "decision": decision,
        });
        let encoded = match serde_json::to_string(&row) {
            Ok(encoded) => encoded,
            Err(error) => {
                tracing::warn!(%error, "序列化结果读取审计失败");
                return;
            }
        };
        let result =
            OpenOptions::new().create(true).append(true).open(&path).and_then(|mut file| {
                writeln!(file, "{encoded}")?;
                file.flush()
            });
        if let Err(error) = result {
            tracing::warn!(path = %path.display(), %error, "写入结果读取审计失败");
        }
    }

    /// 读取结果字节并校验长度与全文 SHA-256。
    ///
    /// 两个读取入口共用同一份校验，避免“按字节读校验、按行读漏校验”这种分叉。
    fn load_verified(&self, result_id: &str, meta: &ResultMeta) -> Result<Vec<u8>, ToolError> {
        let bin_path = self.bin_path(result_id);
        let data = fs::read(&bin_path).map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => {
                ToolError::new(ErrorCode::NotFound, format!("结果 {result_id} 已不在结果库中"))
            }
            _ => ToolError::new(
                ErrorCode::ServerError,
                format!("读取结果文件 {} 失败：{error}", bin_path.display()),
            ),
        })?;
        if sha256_hex(&data) != meta.sha256 || u64::try_from(data.len()).ok() != Some(meta.bytes) {
            return Err(ToolError::new(
                ErrorCode::ResultCorrupt,
                format!("结果 {result_id} 的 SHA-256 校验失败：文件可能被篡改或损坏"),
            ));
        }
        Ok(data)
    }
}

/// 解析句柄并返回 result_id。
///
/// 只接受 `rc://result/<result_id>`，同时兼容 M3 的
/// `rc://result/<run_id>/<result_id>`（取最后一段）。任何路径分隔、
/// 点号或大小写异常都在这里拒绝，调用方不可能借此读到任意本地文件。
fn result_id_from_handle(handle: &str) -> Result<String, ToolError> {
    let trimmed = handle.trim();
    let rest = trimmed.strip_prefix(RESULT_HANDLE_PREFIX).ok_or_else(|| {
        ToolError::invalid_args(format!("句柄必须以 {RESULT_HANDLE_PREFIX} 开头"))
    })?;
    let last = rest
        .split('/')
        .rfind(|segment| !segment.is_empty())
        .ok_or_else(|| ToolError::invalid_args("句柄缺少 result_id"))?;
    let Some(hex) = last.strip_prefix("res_") else {
        return Err(ToolError::invalid_args("句柄里的 result_id 必须形如 res_<48 位十六进制>"));
    };
    if hex.len() != RESULT_ID_RANDOM_BYTES * 2
        || !hex.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(ToolError::invalid_args("句柄里的 result_id 必须形如 res_<48 位十六进制>"));
    }
    Ok(last.to_owned())
}

/// 计算本页结束位置。
///
/// - 永远不越过结果末尾；
/// - 向后对齐到 UTF-8 字符边界（最多多看 3 字节）；
/// - `lines` 模式在窗口内回退到最后一个换行之后；窗口内没有换行时按字节切，
///   保证超长单行也能被分页读完。
fn page_end(data: &[u8], start: usize, limit: u64, mode: ReadMode) -> usize {
    let total = data.len();
    if start >= total {
        return total;
    }
    let wanted = usize::try_from(limit).unwrap_or(usize::MAX);
    let mut end = start.saturating_add(wanted).min(total);
    while end < total && is_continuation_byte(data[end]) {
        end += 1;
    }
    if mode == ReadMode::Lines && end < total {
        if let Some(position) = data[start..end].iter().rposition(|byte| *byte == b'\n') {
            end = start + position + 1;
        }
    }
    end
}

/// 把字节下标回退到最近的 UTF-8 字符边界（最多退 3 字节）。
fn floor_char_boundary(text: &str, limit: usize) -> usize {
    let mut index = limit.min(text.len());
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// 统计选中正文实际包含的行数。
///
/// `line_range::apply` 用 `\n` 连接且结尾不带换行；字节截断后可能留下结尾换行，
/// 因此结尾有换行时不能多加一行。
fn count_selected_lines(content: &str) -> usize {
    if content.is_empty() {
        return 0;
    }
    let newlines = content.matches('\n').count();
    if content.ends_with('\n') { newlines } else { newlines + 1 }
}

/// 按“实际返回的行数”裁剪区间列表。
///
/// 字节上限可能把多区间结果截断在某个区间中间；只保留完整返回的前缀，
/// 尾部半截区间直接丢掉，保证 `ranges` 与 `content` 始终一致。
fn trim_ranges_to_lines(ranges: &[LineRange], line_budget: usize) -> Vec<LineRange> {
    let mut remaining = line_budget;
    let mut kept = Vec::new();
    for range in ranges {
        if remaining == 0 {
            break;
        }
        let take = range.len().min(remaining);
        if take == 0 {
            continue;
        }
        kept.push(LineRange::new(range.start_line, range.start_line + take - 1));
        remaining -= take;
    }
    kept
}

/// UTF-8 续字节判定：0b10xxxxxx 说明这个下标落在多字节字符中间。
fn is_continuation_byte(byte: u8) -> bool {
    byte & 0xC0 == 0x80
}

/// 统计行数：换行个数，末尾没有换行时补一行。
fn count_lines(bytes: &[u8]) -> u64 {
    if bytes.is_empty() {
        return 0;
    }
    let newlines = bytes.iter().filter(|byte| **byte == b'\n').count();
    let trailing = u64::from(!bytes.ends_with(b"\n"));
    u64::try_from(newlines).unwrap_or(u64::MAX).saturating_add(trailing)
}

/// 结果目录覆盖：非空的 `RC_AI_RESULT_DIR` 优先，否则用默认目录。
fn root_from_dir_override(raw: Option<&str>, fallback: PathBuf) -> PathBuf {
    match raw {
        Some(value) if !value.trim().is_empty() => PathBuf::from(value),
        _ => fallback,
    }
}

/// 用户数据目录；解析失败时退回当前目录，保证服务仍能启动。
fn default_data_dir() -> PathBuf {
    dirs::data_dir().or_else(|| std::env::current_dir().ok()).unwrap_or_else(|| PathBuf::from("."))
}

/// 审计文件名里的日期：UTC 的 `YYYYMMDD`。
fn audit_date(unix_secs: i64) -> String {
    let time = OffsetDateTime::from_unix_timestamp(unix_secs).unwrap_or(OffsetDateTime::UNIX_EPOCH);
    format!("{:04}{:02}{:02}", time.year(), u8::from(time.month()), time.day())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// 测试用工具名。
    const TOOL: &str = "agent_output";
    /// 测试用操作员。
    const OPERATOR: &str = "alice";

    /// 建一个隔离的结果库。
    fn store() -> (TempDir, ResultStore) {
        let dir = TempDir::new().unwrap();
        let store = ResultStore::new(dir.path().join("results"));
        (dir, store)
    }

    /// 重写元数据，模拟过期。
    fn expire_meta(store: &ResultStore, result_id: &str) {
        let path = store.meta_path(result_id);
        let mut meta: ResultMeta = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        meta.expires_unix = now_unix() - 1;
        fs::write(&path, serde_json::to_vec(&meta).unwrap()).unwrap();
    }

    #[test]
    fn put_and_read_bytes_roundtrip() {
        let (_dir, store) = store();
        let stored = store.put(TOOL, b"hello world").unwrap();
        let page = store.read(&stored.handle, 0, 1024, ReadMode::Bytes, OPERATOR).unwrap();

        assert_eq!(page.content, "hello world");
        assert_eq!(page.offset, 0);
        assert_eq!(page.next_offset, 11);
        assert!(page.eof);
        assert_eq!(page.total_bytes, 11);
        assert_eq!(page.sha256, sha256_hex(b"hello world"));
        assert_eq!(stored.meta.bytes, 11);
        assert!(!stored.meta.truncated);
        assert!(stored.handle.starts_with(RESULT_HANDLE_PREFIX));
    }

    #[test]
    fn bytes_pagination_walks_every_byte() {
        let (_dir, store) = store();
        let stored = store.put(TOOL, b"0123456789").unwrap();

        let first = store.read(&stored.handle, 0, 4, ReadMode::Bytes, OPERATOR).unwrap();
        assert_eq!(first.content, "0123");
        assert_eq!(first.next_offset, 4);
        assert!(!first.eof);

        let second =
            store.read(&stored.handle, first.next_offset, 4, ReadMode::Bytes, OPERATOR).unwrap();
        assert_eq!(second.content, "4567");
        assert_eq!(second.next_offset, 8);
        assert!(!second.eof);

        let third =
            store.read(&stored.handle, second.next_offset, 4, ReadMode::Bytes, OPERATOR).unwrap();
        assert_eq!(third.content, "89");
        assert_eq!(third.next_offset, 10);
        assert!(third.eof);
    }

    #[test]
    fn offset_at_end_returns_empty_page_and_beyond_end_is_invalid() {
        let (_dir, store) = store();
        let stored = store.put(TOOL, b"abc").unwrap();

        let at_end = store.read(&stored.handle, 3, 10, ReadMode::Bytes, OPERATOR).unwrap();
        assert_eq!(at_end.content, "");
        assert!(at_end.eof);
        assert_eq!(at_end.next_offset, 3);

        let beyond = store.read(&stored.handle, 4, 10, ReadMode::Bytes, OPERATOR).unwrap_err();
        assert_eq!(beyond.code, ErrorCode::InvalidArgs);
        assert!(beyond.message.contains("超过结果长度"));
    }

    #[test]
    fn limit_above_page_cap_is_rejected() {
        let (_dir, store) = store();
        let stored = store.put(TOOL, b"abc").unwrap();

        let error = store
            .read(&stored.handle, 0, MAX_PAGE_BYTES + 1, ReadMode::Bytes, OPERATOR)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgs);
        assert!(error.message.contains("limit"));

        let zero = store.read(&stored.handle, 0, 0, ReadMode::Bytes, OPERATOR).unwrap_err();
        assert_eq!(zero.code, ErrorCode::InvalidArgs);
    }

    #[test]
    fn utf8_characters_are_never_split_across_pages() {
        let (_dir, store) = store();
        let original = "aé中😀z".as_bytes();
        let stored = store.put(TOOL, original).unwrap();

        let mut collected = String::new();
        let mut offset = 0;
        loop {
            let page = store.read(&stored.handle, offset, 3, ReadMode::Bytes, OPERATOR).unwrap();
            collected.push_str(&page.content);
            if page.eof {
                break;
            }
            assert!(page.next_offset > offset, "分页必须前进，否则会死循环");
            offset = page.next_offset;
        }
        assert_eq!(collected, "aé中😀z");
        assert_eq!(collected.as_bytes(), original);
    }

    #[test]
    fn offset_inside_a_multibyte_character_is_rejected() {
        let (_dir, store) = store();
        let stored = store.put(TOOL, "é".as_bytes()).unwrap();

        let error = store.read(&stored.handle, 1, 4, ReadMode::Bytes, OPERATOR).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgs);
        assert!(error.message.contains("字符边界"));
    }

    #[test]
    fn lines_mode_ends_on_line_boundaries() {
        let (_dir, store) = store();
        let stored = store.put(TOOL, b"aaa\nbbb\nccc\n").unwrap();

        let first = store.read(&stored.handle, 0, 6, ReadMode::Lines, OPERATOR).unwrap();
        assert_eq!(first.content, "aaa\n");
        assert_eq!(first.next_offset, 4);

        let second =
            store.read(&stored.handle, first.next_offset, 6, ReadMode::Lines, OPERATOR).unwrap();
        assert_eq!(second.content, "bbb\n");

        let third =
            store.read(&stored.handle, second.next_offset, 6, ReadMode::Lines, OPERATOR).unwrap();
        assert_eq!(third.content, "ccc\n");
        assert!(third.eof);
    }

    #[test]
    fn long_single_line_is_split_instead_of_blowing_the_page() {
        let (_dir, store) = store();
        let stored = store.put(TOOL, &[b'x'; 50]).unwrap();

        let page = store.read(&stored.handle, 0, 10, ReadMode::Lines, OPERATOR).unwrap();
        assert_eq!(page.content.len(), 10);
        assert_eq!(page.next_offset, 10);
        assert!(!page.eof);
    }

    #[test]
    fn tampered_result_is_detected_as_corrupt() {
        let (_dir, store) = store();
        let stored = store.put(TOOL, b"evidence").unwrap();
        let path = store.bin_path(&stored.meta.result_id);
        let mut bytes = fs::read(&path).unwrap();
        bytes[0] ^= 0xFF;
        fs::write(&path, bytes).unwrap();

        let error = store.read(&stored.handle, 0, 64, ReadMode::Bytes, OPERATOR).unwrap_err();
        assert_eq!(error.code, ErrorCode::ResultCorrupt);
        assert!(error.message.contains("SHA-256"));
    }

    #[test]
    fn expired_result_is_rejected_with_result_expired() {
        let (_dir, store) = store();
        let stored = store.put(TOOL, b"gone").unwrap();
        expire_meta(&store, &stored.meta.result_id);

        let error = store.read(&stored.handle, 0, 64, ReadMode::Bytes, OPERATOR).unwrap_err();
        assert_eq!(error.code, ErrorCode::ResultExpired);
    }

    #[test]
    fn handles_reject_paths_and_malformed_ids() {
        let (_dir, store) = store();
        for handle in [
            "C:\\Windows\\win.ini",
            "/etc/passwd",
            "rc://result/../../etc/passwd",
            "rc://result/",
            "rc://result/res_short",
            "rc://result/res_ZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZ",
        ] {
            let error = store.read(handle, 0, 64, ReadMode::Bytes, OPERATOR).unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidArgs, "句柄 {handle} 必须被拒绝");
        }
    }

    #[test]
    fn handle_accepts_run_scoped_form_for_forward_compatibility() {
        let (_dir, store) = store();
        let stored = store.put(TOOL, b"ok").unwrap();
        let scoped = format!("rc://result/run_01J/{}", stored.meta.result_id);
        let page = store.read(&scoped, 0, 64, ReadMode::Bytes, OPERATOR).unwrap();
        assert_eq!(page.content, "ok");
    }

    #[test]
    fn from_lookup_honours_env_overrides() {
        // 覆盖 RC_AI_RESULT_DIR 与 RC_AI_RESULT_TTL_SECS 时必须生效。
        let store = ResultStore::from_lookup(|key| match key {
            ENV_RESULT_DIR => Some("D:\\temp\\custom-results".to_owned()),
            ENV_RESULT_TTL_SECS => Some("60".to_owned()),
            _ => None,
        });
        assert_eq!(store.root(), Path::new("D:\\temp\\custom-results"));
        assert_eq!(store.ttl_secs(), 60);

        // 空目录与非法 TTL 都退回默认值，不能把库指到当前目录。
        let fallback = ResultStore::from_lookup(|key| match key {
            ENV_RESULT_DIR => Some("   ".to_owned()),
            ENV_RESULT_TTL_SECS => Some("not-a-number".to_owned()),
            _ => None,
        });
        assert!(fallback.root().ends_with(DEFAULT_RESULTS_RELATIVE));
        assert_eq!(fallback.ttl_secs(), DEFAULT_RESULT_TTL_SECS);
    }

    #[test]
    fn dir_override_wins_over_default() {
        let fallback = PathBuf::from("default-results");
        assert_eq!(
            root_from_dir_override(Some("D:\\temp\\results"), fallback.clone()),
            PathBuf::from("D:\\temp\\results")
        );
        assert_eq!(root_from_dir_override(Some("   "), fallback.clone()), fallback);
        assert_eq!(root_from_dir_override(None, fallback.clone()), fallback);
    }

    #[test]
    fn purge_expired_removes_bytes_and_metadata() {
        let (_dir, store) = store();
        let stored = store.put(TOOL, b"old").unwrap();
        expire_meta(&store, &stored.meta.result_id);

        assert_eq!(store.purge_expired(), 1);
        assert!(!store.bin_path(&stored.meta.result_id).exists());
        assert!(!store.meta_path(&stored.meta.result_id).exists());
        assert_eq!(store.purge_expired(), 0);
    }

    #[test]
    fn quota_evicts_oldest_results_first() {
        let dir = TempDir::new().unwrap();
        let store = ResultStore::new(dir.path().join("results")).with_quota(10);

        let first = store.put(TOOL, b"12345678").unwrap();
        let second = store.put(TOOL, b"abcdefgh").unwrap();

        assert!(!store.meta_path(&first.meta.result_id).exists());
        assert!(store.meta_path(&second.meta.result_id).exists());
        assert_eq!(
            store.read(&first.handle, 0, 64, ReadMode::Bytes, OPERATOR).unwrap_err().code,
            ErrorCode::NotFound
        );
    }

    #[test]
    fn oversized_result_is_truncated_but_original_size_is_recorded() {
        let (_dir, store) = store();
        let mut bytes = vec![b'a'; MAX_RESULT_BYTES];
        bytes.extend_from_slice(b"tail");

        let stored = store.put(TOOL, &bytes).unwrap();
        assert!(stored.meta.truncated);
        assert_eq!(usize::try_from(stored.meta.bytes).unwrap(), MAX_RESULT_BYTES);
        assert_eq!(usize::try_from(stored.meta.original_bytes).unwrap(), MAX_RESULT_BYTES + 4);
    }

    #[test]
    fn read_writes_audit_without_content() {
        let (_dir, store) = store();
        let stored = store.put(TOOL, b"secret-evidence").unwrap();
        store.read(&stored.handle, 0, 16, ReadMode::Bytes, OPERATOR).unwrap();

        let audit_dir = store.root().join(AUDIT_DIR);
        let mut rows = String::new();
        for entry in fs::read_dir(&audit_dir).unwrap() {
            rows.push_str(&fs::read_to_string(entry.unwrap().path()).unwrap());
        }
        assert!(rows.contains(&stored.meta.result_id));
        assert!(rows.contains(OPERATOR));
        assert!(rows.contains("\"event\":\"result_read\""));
        assert!(!rows.contains("secret-evidence"), "审计不能复制结果正文");
    }

    #[test]
    fn envelope_has_no_body() {
        let (_dir, store) = store();
        let stored = store.put(TOOL, b"body-that-must-not-leak").unwrap();
        let envelope = stored.envelope();

        assert!(envelope["result_handle"].as_str().unwrap().starts_with(RESULT_HANDLE_PREFIX));
        assert_eq!(envelope["bytes"], "body-that-must-not-leak".len());
        assert_eq!(envelope["truncated"], false);
        assert!(envelope.get("content").is_none());
        assert!(!envelope.to_string().contains("body-that-must-not-leak"));
    }

    #[test]
    fn read_lines_returns_requested_range() {
        let (_dir, store) = store();
        let stored = store.put(TOOL, b"l1\nl2\nl3\nl4\nl5\n").unwrap();

        let page = store.read_lines(&stored.handle, "2-4", OPERATOR).unwrap();

        assert_eq!(page.content, "l2\nl3\nl4");
        assert_eq!(page.ranges, vec![LineRange::new(2, 4)]);
        assert_eq!(page.matched_lines, 3);
        assert_eq!(page.returned_lines, 3);
        assert_eq!(page.total_lines, 5);
        assert!(!page.truncated);
        assert_eq!(page.next_line, None);
    }

    #[test]
    fn read_lines_merges_and_dedups_overlapping_ranges() {
        let (_dir, store) = store();
        let stored = store.put(TOOL, b"l1\nl2\nl3\nl4\nl5\n").unwrap();

        let page = store.read_lines(&stored.handle, "1-3,2-5", OPERATOR).unwrap();

        // 重叠区间合并后是连续的 1..=5，正文不能出现重复行。
        assert_eq!(page.ranges, vec![LineRange::new(1, 5)]);
        assert_eq!(page.content, "l1\nl2\nl3\nl4\nl5");
        assert_eq!(page.returned_lines, 5);
    }

    #[test]
    fn read_lines_rejects_invalid_selector() {
        let (_dir, store) = store();
        let stored = store.put(TOOL, b"a\nb\n").unwrap();

        let syntax = store.read_lines(&stored.handle, "abc", OPERATOR).unwrap_err();
        assert_eq!(syntax.code, ErrorCode::InvalidArgs);
        assert!(syntax.message.contains("abc"));

        // 选择器过长同样按参数错误处理，避免一条请求拖垮解析。
        let long = "1-2,".repeat(200);
        let too_long = store.read_lines(&stored.handle, &long, OPERATOR).unwrap_err();
        assert_eq!(too_long.code, ErrorCode::InvalidArgs);
    }

    #[test]
    fn read_lines_reports_line_truncation_with_next_line() {
        let (_dir, store) = store();
        // 2500 行、每行 1 字节：只会触发 2000 行上限，不会先撞上 16 KiB 字节上限。
        let stored = store.put(TOOL, "x\n".repeat(2_500).as_bytes()).unwrap();

        let page = store.read_lines(&stored.handle, "raw", OPERATOR).unwrap();

        assert!(page.truncated);
        assert_eq!(page.total_lines, 2_500);
        assert_eq!(page.matched_lines, 2_500);
        assert_eq!(page.returned_lines, line_range::DEFAULT_MAX_LINES);
        assert_eq!(page.ranges, vec![LineRange::new(1, line_range::DEFAULT_MAX_LINES)]);
        assert_eq!(page.next_line, Some(line_range::DEFAULT_MAX_LINES + 1));
        assert!(page.note.is_none());
    }

    #[test]
    fn read_lines_notes_when_first_line_exceeds_page_limit() {
        let (_dir, store) = store();
        let long_line = "a".repeat(usize::try_from(MAX_PAGE_BYTES).unwrap() + 100);
        let stored = store.put(TOOL, long_line.as_bytes()).unwrap();

        let page = store.read_lines(&stored.handle, "1", OPERATOR).unwrap();

        assert!(page.truncated);
        assert_eq!(page.content.len(), usize::try_from(MAX_PAGE_BYTES).unwrap());
        assert_eq!(page.returned_lines, 1);
        assert_eq!(page.ranges, vec![LineRange::new(1, 1)]);
        assert!(page.note.is_some(), "首行放不下时必须解释为什么只给了半行");
        assert_eq!(page.next_line, None);
    }

    #[test]
    fn read_lines_trims_ranges_after_byte_truncation() {
        let (_dir, store) = store();
        // 两行各 10000 字节：20001 字节的选中正文会被 16 KiB 截断在第 1 行之后。
        let line_one = "a".repeat(10_000);
        let line_two = "b".repeat(10_000);
        let body = format!("{line_one}\nmiddle\n{line_two}");
        let stored = store.put(TOOL, body.as_bytes()).unwrap();

        let page = store.read_lines(&stored.handle, "1,3", OPERATOR).unwrap();

        assert!(page.truncated);
        assert_eq!(page.returned_lines, 1);
        assert_eq!(page.ranges, vec![LineRange::new(1, 1)], "被切掉的第 3 行不能留在 ranges 里");
        assert_eq!(page.content, format!("{line_one}\n"));
        assert_eq!(page.next_line, Some(2));
    }

    #[test]
    fn read_lines_rejects_tampered_result() {
        let (_dir, store) = store();
        let stored = store.put(TOOL, b"original\n").unwrap();
        // 同长度改写：长度校验仍通过，只有 SHA-256 能发现篡改。
        fs::write(store.bin_path(&stored.meta.result_id), b"tampered\n").unwrap();

        let error = store.read_lines(&stored.handle, "1", OPERATOR).unwrap_err();
        assert_eq!(error.code, ErrorCode::ResultCorrupt);

        let mut rows = String::new();
        for entry in fs::read_dir(store.root().join(AUDIT_DIR)).unwrap() {
            rows.push_str(&fs::read_to_string(entry.unwrap().path()).unwrap());
        }
        assert!(rows.contains("\"event\":\"result_read_rejected\""));
    }

    #[test]
    fn read_lines_audit_has_no_content() {
        let (_dir, store) = store();
        let stored = store.put(TOOL, b"secret-line\nother\n").unwrap();

        let page = store.read_lines(&stored.handle, "1", OPERATOR).unwrap();
        assert_eq!(page.content, "secret-line");

        let mut rows = String::new();
        for entry in fs::read_dir(store.root().join(AUDIT_DIR)).unwrap() {
            rows.push_str(&fs::read_to_string(entry.unwrap().path()).unwrap());
        }
        assert!(rows.contains("\"event\":\"result_read\""));
        assert!(rows.contains("\"mode\":\"line_range\""));
        assert!(!rows.contains("secret-line"), "审计不能复制结果正文");
    }
}
