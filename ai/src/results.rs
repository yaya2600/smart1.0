//! 大工具结果库（M2 `.15`）。
//!
//! 目的：上下文里只放“压缩视图 + 句柄”，原文按页回读，保证证据不丢。
//!
//! 设计取舍：
//! - 进程内内存表，不落盘：run 结束后原文仍可由 agent / loot 重新取回，
//!   落盘会引入清理与权限问题；
//! - 句柄统一 `rc://result/<16 位十六进制>`，`result_read` 只接受这个前缀，
//!   避免模型把任意字符串当文件路径传入；
//! - 容量固定为 [`MAX_STORED_RESULTS`] 条，超出按 FIFO 淘汰，防止长跑进程
//!   被大输出吃满内存。

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::tools::Args;
use super::types::{ToolError, ToolOutcome};

/// 句柄前缀；`result_read` 用它拒绝任意字符串。
pub const RESULT_HANDLE_PREFIX: &str = "rc://result/";
/// 句柄里的摘要长度（十六进制字符数）。
pub const RESULT_ID_HEX_CHARS: usize = 16;
/// 结果库最多保留的条目数。
pub const MAX_STORED_RESULTS: usize = 256;
/// 结果库内存总字节上限（32 MiB），防止少量超大输出累积撑爆内存。
pub const MAX_STORED_RESULT_BYTES: usize = 32 * 1024 * 1024;
/// `result_read` 单页默认字节数。
pub const DEFAULT_PAGE_BYTES: usize = 16 * 1024;
/// `result_read` 单页最大字节数，避免模型一次把整份原文拖回上下文。
pub const MAX_PAGE_BYTES: usize = 256 * 1024;

/// 一条被外置的工具结果。
#[derive(Debug, Clone)]
struct StoredResult {
    /// 产生该结果的工具名，回读时一并返回，便于模型确认来源。
    tool: String,
    /// 产生该结果的 run ID，用于审计与归属展示。
    run_id: String,
    /// 原文，逐字节保留。
    text: String,
}

/// 结果库内部状态。
#[derive(Debug, Default)]
struct Store {
    /// 插入顺序，用于 FIFO 淘汰。
    order: VecDeque<String>,
    /// 句柄到原文的映射。
    items: HashMap<String, StoredResult>,
    /// 当前驻留原文的总字节数。
    total_bytes: usize,
}

impl Store {
    /// 写入一条结果并按条数与总字节双上限做 FIFO 淘汰；单条超总上限时拒绝入库返回 `None`。
    fn insert_capped(
        &mut self,
        run_id: &str,
        tool: &str,
        text: &str,
        max_items: usize,
        max_bytes: usize,
    ) -> Option<String> {
        if text.len() > max_bytes {
            return None;
        }
        let handle = handle_for(tool, text);
        if self.items.contains_key(&handle) {
            return Some(handle);
        }
        self.total_bytes = self.total_bytes.saturating_add(text.len());
        self.order.push_back(handle.clone());
        self.items.insert(
            handle.clone(),
            StoredResult {
                tool: tool.to_owned(),
                run_id: run_id.to_owned(),
                text: text.to_owned(),
            },
        );
        while self.order.len() > max_items || self.total_bytes > max_bytes {
            let Some(expired) = self.order.pop_front() else {
                break;
            };
            if let Some(removed) = self.items.remove(&expired) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.text.len());
            }
        }
        Some(handle)
    }
}

/// 进程级结果库。
fn store_lock() -> &'static Mutex<Store> {
    static STORE: OnceLock<Mutex<Store>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(Store::default()))
}

/// 计算句柄；同一份内容共享同一句柄，天然去重。
#[must_use]
pub fn handle_for(tool: &str, text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(tool.as_bytes());
    hasher.update([0u8]);
    hasher.update(text.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(RESULT_ID_HEX_CHARS);
    for byte in digest.iter().take(RESULT_ID_HEX_CHARS / 2) {
        hex.push_str(&format!("{byte:02x}"));
    }
    format!("{RESULT_HANDLE_PREFIX}{hex}")
}

/// 把一份超长结果存入结果库，返回句柄。
///
/// 锁中毒或单条结果超过 [`MAX_STORED_RESULT_BYTES`] 时返回 `None`：
/// 调用方退回内联截断，不让单次大输出把内存撑爆。
pub fn store(run_id: &str, tool: &str, text: &str) -> Option<String> {
    let mut guard = store_lock().lock().ok()?;
    guard.insert_capped(run_id, tool, text, MAX_STORED_RESULTS, MAX_STORED_RESULT_BYTES)
}

/// 一页回读结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultPage {
    /// 本页正文。
    pub text: String,
    /// 本页起始字节。
    pub offset: usize,
    /// 原文总字节数。
    pub total_bytes: usize,
    /// 产生该结果的工具名。
    pub tool: String,
    /// 产生该结果的 run ID。
    pub run_id: String,
    /// 下一页起始字节；`None` 表示已到结尾。
    pub next_offset: Option<usize>,
}

/// 按字节区间回读；边界落在 UTF-8 中间时自动向外扩到字符边界。
pub fn read(handle: &str, offset: usize, limit: usize) -> Result<ResultPage, ToolError> {
    if !handle.starts_with(RESULT_HANDLE_PREFIX) {
        return Err(ToolError::invalid(format!("result_id 必须以 {RESULT_HANDLE_PREFIX} 开头")));
    }
    let guard = store_lock()
        .lock()
        .map_err(|_| ToolError::new("RESULT_STORE_UNAVAILABLE", "结果库锁中毒，无法回读"))?;
    let stored = guard
        .items
        .get(handle)
        .ok_or_else(|| ToolError::not_found(format!("结果 `{handle}` 不存在或已被淘汰")))?;
    let total_bytes = stored.text.len();
    let start = offset.min(total_bytes);
    let start = floor_char_boundary(&stored.text, start);
    let limit = limit.clamp(1, MAX_PAGE_BYTES);
    let end = floor_char_boundary(&stored.text, start.saturating_add(limit).min(total_bytes));
    let end = end.max(start);
    let next_offset = if end < total_bytes { Some(end) } else { None };
    Ok(ResultPage {
        text: stored.text[start..end].to_owned(),
        offset: start,
        total_bytes,
        tool: stored.tool.clone(),
        run_id: stored.run_id.clone(),
        next_offset,
    })
}

/// 把字节位置向下对齐到 UTF-8 字符边界。
fn floor_char_boundary(text: &str, mut index: usize) -> usize {
    if index >= text.len() {
        return text.len();
    }
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// `result_read` 工具实现：分页回读已外置的工具结果。
pub fn run_read(args: &Value, page_bytes: usize) -> Result<ToolOutcome, ToolError> {
    let args = Args::new(args);
    let handle = args.required_str("result_id")?;
    let offset = args.optional_u64("offset", 0, u64::MAX)?.unwrap_or(0) as usize;
    let limit = args
        .optional_u64("limit", 1, MAX_PAGE_BYTES as u64)?
        .map_or(page_bytes.clamp(1, MAX_PAGE_BYTES), |value| value as usize);
    let page = read(handle, offset, limit)?;
    Ok(ToolOutcome::text(json!({
        "result_id": handle,
        "offset": page.offset,
        "total_bytes": page.total_bytes,
        "tool": page.tool,
        "run_id": page.run_id,
        "next_offset": page.next_offset,
        "text": page.text,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 短结果也能存能取，句柄稳定可复现。
    #[test]
    fn store_and_read_roundtrip() {
        let handle = store("run-1", "agent_exec", "hello").expect("store");
        assert!(handle.starts_with(RESULT_HANDLE_PREFIX));
        let page = read(&handle, 0, 1024).expect("read");
        assert_eq!(page.text, "hello");
        assert_eq!(page.next_offset, None);
    }

    /// 分页按字节推进，且不切开多字节字符。
    #[test]
    fn read_pages_respect_char_boundary() {
        let text = "中文输出".repeat(64);
        let handle = store("run-2", "agent_exec", &text).expect("store");
        let first = read(&handle, 0, 7).expect("page1");
        assert!(first.text.chars().all(|ch| ch != '\u{fffd}'));
        let next = first.next_offset.expect("还有下一页");
        let second = read(&handle, next, 7).expect("page2");
        assert!(first.text.len() + second.text.len() <= text.len());
    }

    /// 非 `rc://result/` 句柄一律拒绝。
    #[test]
    fn rejects_foreign_handle() {
        let error = read("/etc/passwd", 0, 16).expect_err("应拒绝");
        assert_eq!(error.code, "INVALID_ARGS");
    }

    /// 不存在的句柄给出 NOT_FOUND，而不是空页。
    #[test]
    fn missing_handle_is_not_found() {
        let error = read("rc://result/0000000000000000", 0, 16).expect_err("应失败");
        assert_eq!(error.code, "NOT_FOUND");
    }

    /// 超过总字节上限时按 FIFO 淘汰旧条目，且拒绝超过总上限的单条超大结果。
    #[test]
    fn byte_cap_evicts_oldest_and_rejects_oversize_single_item() {
        let mut s = Store::default();
        let h1 = s.insert_capped("r", "t", "aaaaaaaaaa", 10, 16).expect("10 字节应入库");
        assert_eq!(s.total_bytes, 10);
        let h2 = s.insert_capped("r", "t", "bbbbbbbbbb", 10, 16).expect("再入 10 字节应淘汰 h1");
        assert!(!s.items.contains_key(&h1), "最旧条目应被总字节上限淘汰");
        assert!(s.items.contains_key(&h2));
        assert_eq!(s.total_bytes, 10);
        assert!(s.insert_capped("r", "t", &"x".repeat(17), 10, 16).is_none(), "单条超上限应拒收");
    }
}
