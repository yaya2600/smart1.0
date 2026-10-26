//! 工具调用记录库：把每一次 MCP 工具调用（成功、失败、被策略拒绝）追加到本机 JSONL。
//!
//! 用途见 `docs/AI-OPERATOR-PLAN.md` §12：master 的「AI 运行面板」要展示最近调用，
//! 让操作员不翻日志也能看清模型刚刚做了什么。
//!
//! 设计约束：
//! - 只记录元数据（工具名、目标、状态、耗时、结果句柄），**绝不记录参数正文或输出正文**；
//! - 追加写 + 单一 `.lock` 文件做跨进程互斥，MCP 与 CLI 可以同时写；
//! - 文件超过上限时按「保留最近 N 条」重写，避免长期运行把磁盘写满；
//! - 坏行跳过并告警，不因一行损坏让整个面板失效。
//!
//! 存储布局：`<路径>` 默认 `<用户数据目录>/red-cell/ai/calls.jsonl`，
//! 锁文件为同目录下的 `calls.jsonl.lock`。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::approval::{default_data_dir, format_rfc3339, now_unix, random_hex};
use crate::error::{ErrorCode, ToolError};

/// 调用记录文件覆盖环境变量；测试与隔离环境用它指向临时文件。
pub const ENV_CALL_LOG_FILE: &str = "RC_AI_CALL_LOG";
/// 默认相对路径（位于用户数据目录下）。
const DEFAULT_CALL_LOG_RELATIVE: &str = "red-cell/ai/calls.jsonl";
/// 锁文件后缀；与审批库保持同一命名习惯。
const LOCK_FILE_SUFFIX: &str = ".lock";
/// call_id 随机字节数：12 字节 = 24 个十六进制字符，足够区分一次会话内的调用。
const CALL_ID_RANDOM_BYTES: usize = 12;
/// 面板默认读取条数：与产品要求的「最近 20 条」一致。
pub const DEFAULT_LIST_LIMIT: usize = 20;
/// 面板单次最多读取条数，避免一次把整个文件搬进内存。
pub const MAX_LIST_LIMIT: usize = 200;
/// 默认单文件上限：4 MiB。一条记录约 300 字节，相当于一万多条历史。
pub const DEFAULT_MAX_BYTES: u64 = 4 * 1024 * 1024;
/// 超过上限时保留的最近记录数：留出足够历史，又不至于频繁触发重写。
pub const DEFAULT_KEEP_RECORDS: usize = 1000;

/// 一次调用的结果状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallStatus {
    /// 工具正常返回（业务数据可能带 `ok=false` 之外的错误码由 `error_code` 单独表达）。
    Ok,
    /// 工具执行失败，或被策略拒绝；具体原因见 `error_code`。
    Error,
}

impl CallStatus {
    /// 协议里的字符串形式，也是落盘值。
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Error => "error",
        }
    }
}

/// 一条工具调用记录；与 `calls.jsonl` 的一行一一对应。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallRecord {
    /// 调用主键，`call_` + 24 位十六进制。
    pub call_id: String,
    /// 工具名，例如 `agent_exec`。
    pub tool: String,
    /// 关联 agent；不是 agent 级工具时为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    /// 本次调用的主目标（agent / 监听器 / 审批单 / 结果句柄）；无目标时为空串。
    pub target: String,
    /// 策略风险级别：`read` / `confirm` / `danger`；未知工具为 `unknown`。
    pub risk: String,
    /// 是否写工具；面板据此在 `write_tools=false` 时隐藏写操作。
    pub write: bool,
    /// 结果状态。
    pub status: CallStatus,
    /// 失败时的稳定错误码（例如 `APPROVAL_REQUIRED`），成功时为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    /// 工具执行耗时，单位毫秒。
    pub duration_ms: u64,
    /// 外置结果的句柄；没有外置时为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_handle: Option<String>,
    /// 结果是否因分页或大小上限被截断。
    pub truncated: bool,
    /// 发起调用的操作员。
    pub operator: String,
    /// MCP 进程会话 ID。
    pub session_id: String,
    /// 创建时间（Unix 秒）。
    pub created_unix: i64,
    /// 创建时间（RFC3339），供界面直接显示。
    pub created_at: String,
}

/// 待写入的一条调用记录；调用方只提供元数据，正文由本模块生成。
#[derive(Debug, Clone)]
pub struct NewCall<'a> {
    /// 工具名。
    pub tool: &'a str,
    /// 关联 agent。
    pub agent_id: Option<&'a str>,
    /// 主目标。
    pub target: &'a str,
    /// 策略风险级别。
    pub risk: &'a str,
    /// 是否写工具。
    pub write: bool,
    /// 结果状态。
    pub status: CallStatus,
    /// 失败错误码。
    pub error_code: Option<&'a str>,
    /// 耗时（毫秒）。
    pub duration_ms: u64,
    /// 结果句柄。
    pub result_handle: Option<&'a str>,
    /// 是否截断。
    pub truncated: bool,
    /// 操作员。
    pub operator: &'a str,
    /// 会话 ID。
    pub session_id: &'a str,
}

/// 本机调用记录库句柄。所有方法都直接读写文件，不持有长期内存状态。
#[derive(Debug, Clone)]
pub struct CallLogStore {
    /// JSONL 文件路径。
    path: PathBuf,
    /// 单文件上限，单位字节。
    max_bytes: u64,
    /// 触发重写时保留的最近记录数。
    keep_records: usize,
}

impl CallLogStore {
    /// 用指定文件路径创建句柄。不会立即创建目录。
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into(), max_bytes: DEFAULT_MAX_BYTES, keep_records: DEFAULT_KEEP_RECORDS }
    }

    /// 覆盖轮转阈值；主要给测试用，生产走默认 4 MiB / 1000 条。
    #[must_use]
    pub fn with_rotation(mut self, max_bytes: u64, keep_records: usize) -> Self {
        self.max_bytes = max_bytes.max(1);
        self.keep_records = keep_records.max(1);
        self
    }

    /// 读取 `RC_AI_CALL_LOG`，否则落到用户数据目录。
    #[must_use]
    pub fn from_env() -> Self {
        let path = match std::env::var(ENV_CALL_LOG_FILE) {
            Ok(value) if !value.trim().is_empty() => PathBuf::from(value),
            _ => default_data_dir().join(DEFAULT_CALL_LOG_RELATIVE),
        };
        Self::new(path)
    }

    /// 当前调用记录文件路径。
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 追加一条记录，返回写入后的完整记录（含生成的 `call_id` 与时间）。
    ///
    /// 写失败返回 `SERVER_ERROR`；调用方应当只告警、不因此让工具调用失败。
    pub fn record(&self, entry: NewCall<'_>) -> Result<CallRecord, ToolError> {
        let created_unix = now_unix();
        let record = CallRecord {
            call_id: format!("call_{}", random_hex(CALL_ID_RANDOM_BYTES)),
            tool: entry.tool.to_owned(),
            agent_id: entry.agent_id.map(str::to_owned),
            target: entry.target.to_owned(),
            risk: entry.risk.to_owned(),
            write: entry.write,
            status: entry.status,
            error_code: entry.error_code.map(str::to_owned),
            duration_ms: entry.duration_ms,
            result_handle: entry.result_handle.map(str::to_owned),
            truncated: entry.truncated,
            operator: entry.operator.to_owned(),
            session_id: entry.session_id.to_owned(),
            created_unix,
            created_at: format_rfc3339(created_unix),
        };
        let line = serde_json::to_string(&record).map_err(|error| {
            ToolError::new(ErrorCode::ServerError, format!("序列化调用记录失败：{error}"))
        })?;

        self.with_write_lock(|| {
            let mut file =
                OpenOptions::new().create(true).append(true).open(&self.path).map_err(|error| {
                    ToolError::new(
                        ErrorCode::ServerError,
                        format!("打开调用记录 {} 失败：{error}", self.path.display()),
                    )
                })?;
            file.write_all(line.as_bytes())
                .and_then(|()| file.write_all(b"\n"))
                .and_then(|()| file.flush())
                .map_err(|error| {
                    ToolError::new(
                        ErrorCode::ServerError,
                        format!("写入调用记录 {} 失败：{error}", self.path.display()),
                    )
                })?;
            self.rotate_if_needed()
        })?;

        tracing::info!(
            call_id = %record.call_id,
            tool = %record.tool,
            status = record.status.as_str(),
            duration_ms = record.duration_ms,
            "工具调用已记录"
        );
        Ok(record)
    }

    /// 读取最近 `limit` 条记录，按时间倒序（最新在前）。文件不存在时返回空列表。
    pub fn list(&self, limit: usize) -> Result<Vec<CallRecord>, ToolError> {
        if limit == 0 || limit > MAX_LIST_LIMIT {
            return Err(ToolError::invalid_args(format!(
                "调用记录条数必须在 1..={MAX_LIST_LIMIT} 之间，收到 {limit}"
            )));
        }
        let text = match fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => {
                return Err(ToolError::new(
                    ErrorCode::ServerError,
                    format!("读取调用记录 {} 失败：{error}", self.path.display()),
                ));
            }
        };
        let mut records = Vec::new();
        for (index, line) in text.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            match serde_json::from_str::<CallRecord>(trimmed) {
                Ok(record) => records.push(record),
                Err(error) => {
                    tracing::warn!(
                        path = %self.path.display(),
                        line = index + 1,
                        %error,
                        "调用记录存在无法解析的行，已跳过"
                    );
                }
            }
        }
        // 文件按追加顺序保存（旧 → 新）；倒序后截断即「最近 N 条」。
        records.reverse();
        records.truncate(limit);
        Ok(records)
    }

    /// 在调用记录独占锁内执行一次写操作。
    ///
    /// 与审批库同一套做法：锁的是独立 `.lock` 文件，而不是数据文件本身，
    /// 这样读取方（master 面板）不会被写入方的锁挡住。
    fn with_write_lock<T>(
        &self,
        action: impl FnOnce() -> Result<T, ToolError>,
    ) -> Result<T, ToolError> {
        let lock_path = self.lock_path();
        if let Some(parent) = lock_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|error| {
                ToolError::new(
                    ErrorCode::ServerError,
                    format!("创建调用记录目录 {} 失败：{error}", parent.display()),
                )
            })?;
        }
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(|error| {
                ToolError::new(
                    ErrorCode::ServerError,
                    format!("打开调用记录锁 {} 失败：{error}", lock_path.display()),
                )
            })?;
        // 阻塞式独占锁：持锁时间只有一次追加，最多加一次轮转重写。
        file.lock().map_err(|error| {
            ToolError::new(
                ErrorCode::ServerError,
                format!("获取调用记录锁 {} 失败：{error}", lock_path.display()),
            )
        })?;
        let result = action();
        if let Err(error) = file.unlock() {
            // 释放失败只会让锁延迟到句柄关闭，不影响本次结果。
            tracing::warn!(%error, path = %lock_path.display(), "释放调用记录锁失败");
        }
        result
    }

    /// 锁文件路径：数据文件名后追加 `.lock`。
    fn lock_path(&self) -> PathBuf {
        let mut name = self.path.file_name().map(|value| value.to_os_string()).unwrap_or_default();
        name.push(LOCK_FILE_SUFFIX);
        self.path.with_file_name(name)
    }

    /// 文件超过上限时重写为「最近 N 条合法记录」。
    ///
    /// 调用方必须持有写锁，否则可能与其他进程的追加互相覆盖。
    fn rotate_if_needed(&self) -> Result<(), ToolError> {
        let len = match fs::metadata(&self.path) {
            Ok(metadata) => metadata.len(),
            Err(_) => return Ok(()),
        };
        if len <= self.max_bytes {
            return Ok(());
        }
        let text = fs::read_to_string(&self.path).map_err(|error| {
            ToolError::new(
                ErrorCode::ServerError,
                format!("读取调用记录 {} 失败：{error}", self.path.display()),
            )
        })?;
        let kept: Vec<&str> = text
            .lines()
            .rev()
            .filter(|line| serde_json::from_str::<CallRecord>(line.trim()).is_ok())
            .take(self.keep_records)
            .collect();

        let mut output = String::with_capacity(text.len().min(64 * 1024));
        for line in kept.into_iter().rev() {
            output.push_str(line.trim());
            output.push('\n');
        }

        let mut temp_name =
            self.path.file_name().map(|value| value.to_os_string()).unwrap_or_default();
        temp_name.push(".tmp");
        let temp_path = self.path.with_file_name(temp_name);
        fs::write(&temp_path, output.as_bytes()).map_err(|error| {
            ToolError::new(
                ErrorCode::ServerError,
                format!("写入调用记录临时文件 {} 失败：{error}", temp_path.display()),
            )
        })?;
        fs::rename(&temp_path, &self.path).map_err(|error| {
            ToolError::new(
                ErrorCode::ServerError,
                format!("替换调用记录 {} 失败：{error}", self.path.display()),
            )
        })?;
        tracing::info!(
            path = %self.path.display(),
            kept = self.keep_records,
            "调用记录超过上限，已按最近记录重写"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试用记录构造器，字段可按需覆盖。
    fn sample<'a>(tool: &'a str, status: CallStatus) -> NewCall<'a> {
        NewCall {
            tool,
            agent_id: Some("0x1234"),
            target: "0x1234",
            risk: "read",
            write: false,
            status,
            error_code: None,
            duration_ms: 12,
            result_handle: None,
            truncated: false,
            operator: "tester",
            session_id: "mcp_test",
        }
    }

    #[test]
    fn record_and_list_returns_newest_first() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = CallLogStore::new(dir.path().join("calls.jsonl"));

        let first = store.record(sample("agent_list", CallStatus::Ok)).unwrap();
        let second = store.record(sample("agent_show", CallStatus::Error)).unwrap();

        let listed = store.list(20).unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].call_id, second.call_id);
        assert_eq!(listed[1].call_id, first.call_id);
        assert_eq!(listed[0].status, CallStatus::Error);
        assert_eq!(listed[0].tool, "agent_show");
        assert!(!listed[0].created_at.is_empty());
    }

    #[test]
    fn list_limit_is_validated_and_capped() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = CallLogStore::new(dir.path().join("calls.jsonl"));

        assert!(store.list(0).is_err());
        assert!(store.list(MAX_LIST_LIMIT + 1).is_err());
        assert!(store.list(1).unwrap().is_empty());
    }

    #[test]
    fn list_skips_broken_lines_without_failing() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("calls.jsonl");
        let store = CallLogStore::new(&path);
        store.record(sample("agent_list", CallStatus::Ok)).unwrap();
        let mut text = fs::read_to_string(&path).unwrap();
        text.push_str("{this is not json}\n");
        fs::write(&path, text).unwrap();

        let listed = store.list(20).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].tool, "agent_list");
    }

    #[test]
    fn rotation_keeps_only_recent_records() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("calls.jsonl");
        // 单条记录约 300 字节；阈值设成 1 字节保证每次写完都触发轮转。
        let store = CallLogStore::new(&path).with_rotation(1, 3);
        for index in 0..6 {
            let tool = format!("tool_{index}");
            store.record(sample(&tool, CallStatus::Ok)).unwrap();
        }

        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 3, "轮转后应只保留最近 3 条");
        let listed = store.list(10).unwrap();
        assert_eq!(listed.len(), 3);
        assert_eq!(listed[0].tool, "tool_5");
        assert_eq!(listed[2].tool, "tool_3");
    }

    #[test]
    fn record_contains_metadata_but_no_payload_fields() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = CallLogStore::new(dir.path().join("calls.jsonl"));
        let mut entry = sample("result_read", CallStatus::Ok);
        entry.result_handle = Some("rc://result/res_abc");
        entry.truncated = true;
        let record = store.record(entry).unwrap();

        let value = serde_json::to_value(&record).unwrap();
        let object = value.as_object().unwrap();
        for forbidden in ["message", "output", "content", "args", "data"] {
            assert!(!object.contains_key(forbidden), "调用记录不得包含正文或参数：{forbidden}");
        }
        assert_eq!(value["result_handle"], "rc://result/res_abc");
        assert_eq!(value["truncated"], true);
        assert_eq!(value["status"], "ok");
    }

    #[test]
    fn record_ids_are_unique() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = CallLogStore::new(dir.path().join("calls.jsonl"));
        let first = store.record(sample("agent_list", CallStatus::Ok)).unwrap();
        let second = store.record(sample("agent_list", CallStatus::Ok)).unwrap();
        assert_ne!(first.call_id, second.call_id);
        assert!(first.call_id.starts_with("call_"));
    }

    #[test]
    fn lock_file_sits_next_to_data_file() {
        let store = CallLogStore::new("C:/tmp/calls.jsonl");
        let lock = store.lock_path();
        assert_eq!(lock.file_name().unwrap(), "calls.jsonl.lock");
    }
}
