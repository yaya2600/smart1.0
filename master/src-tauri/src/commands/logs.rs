//! 运行日志页命令：只读当前进程实际在写的日志目录。
//!
//! 目录来源以 core 为准：`logging::active_log_directory()` 返回初始化时
//! 真正打开成功的目录（含 exe 同级不可写时降级到 `%LOCALAPPDATA%` 或
//! 临时目录的情况）；初始化尚未执行或失败时回退到
//! `default_log_directory()`（exe 同级 `logs/`），保证页面仍能给出路径。
//! 命令层不再自行猜第二套规则，避免「日志写在 A、页面读 B」。
//!
//! 读取模型：前端拿 `offset`（已读到的字节偏移）轮询 `logs_tail`，
//! 只传增量，不整文件重读；文件被 20 份环形覆盖截断时 `offset > size`，
//! 返回 `reset = true` 让前端清屏后从文件头重新跟随。
//!

use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde_json::{Value, json};

/// 日志目录名，与 `core/src/logging/file_writer.rs` 的 `LOG_DIR_NAME` 同值。
const LOG_DIR_NAME: &str = "logs";

/// 日志文件扩展名；列表与读取都只认这一种，顺带挡住借文件名读任意文件。
const LOG_EXTENSION: &str = "log";

/// 默认单次增量读取上限（256 KiB）。按 2 秒轮询估算，可吞掉约 128 KiB/s 的日志量。
const DEFAULT_TAIL_BYTES: u64 = 256 * 1024;

/// 单次增量读取硬上限（4 MiB），防止前端误传超大值把 IPC 撑爆。
const MAX_TAIL_BYTES: u64 = 4 * 1024 * 1024;

/// 单次读取下限；0 字节读取没有意义，统一抬到 1。
const MIN_TAIL_BYTES: u64 = 1;

/// 推导日志目录：以 core 的实际写入目录为准，取不到才按老规则兜底。
///
/// 顺序：`active_log_directory()`（初始化时打开成功的目录，可能已降级）
/// → `default_log_directory()`（exe 同级 `logs/`）→ 命令层三级兜底。
/// 最后一层只为 `current_exe()` 在受限环境失败时仍能返回路径，不让页面报错。
fn log_directory() -> PathBuf {
    smartlink_core::logging::active_log_directory()
        .or_else(|| smartlink_core::logging::default_log_directory().ok())
        .unwrap_or_else(|| match std::env::current_exe() {
            Ok(exe) => match exe.parent() {
                Some(dir) => dir.join(LOG_DIR_NAME),
                None => PathBuf::from(LOG_DIR_NAME),
            },
            Err(_) => match std::env::current_dir() {
                Ok(dir) => dir.join(LOG_DIR_NAME),
                Err(_) => PathBuf::from(LOG_DIR_NAME),
            },
        })
}

/// 校验前端传来的文件名：必须是纯文件名且以 `.log` 结尾。
///
/// 拒绝路径分隔符与 `..`，再用 `components` 复核只有一段，
/// 确保 `logs_tail` 不可能被拼成 `../../某文件` 读到日志目录之外。
fn sanitize_file_name(input: &str) -> Result<String, String> {
    if input.is_empty() {
        return Err("日志文件名不能为空".to_string());
    }
    if input.contains('/') || input.contains('\\') {
        return Err(format!("日志文件名不能包含路径分隔符：{input}"));
    }
    if input == "." || input == ".." {
        return Err(format!("日志文件名不合法：{input}"));
    }
    let path = Path::new(input);
    if path.components().count() != 1 {
        return Err(format!("日志文件名不合法：{input}"));
    }
    match path.extension().and_then(|ext| ext.to_str()) {
        Some(ext) if ext.eq_ignore_ascii_case(LOG_EXTENSION) => Ok(input.to_string()),
        _ => Err(format!("只允许读取 .{LOG_EXTENSION} 日志文件：{input}")),
    }
}

/// 偏移是否已经越过文件末尾。
///
/// 日志按 20 份环形覆盖：写满第 20 份会回到第 1 份从头截断，
/// 前端持有的旧偏移于是大于新文件大小，此时只能清屏重读。
fn is_reset_needed(size: u64, offset: u64) -> bool {
    offset > size
}

/// 把同步文件 I/O 投递到阻塞线程池执行，避免卡住 Tokio 异步工作线程。
async fn run_blocking<T, F>(task: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(task)
        .await
        .map_err(|error| format!("日志任务异常中止：{error}"))?
}

/// 列出日志目录下的所有 `.log` 文件。
///
/// 目录不存在时返回空数组而不是错误：首次启动、日志尚未落盘的场景
/// 属于正常状态，前端应显示空态而不是红色报错。
#[tauri::command]
pub async fn logs_list() -> Result<Value, String> {
    run_blocking(logs_list_blocking).await
}

/// `logs_list` 的同步实现，只在阻塞线程池中运行。
fn logs_list_blocking() -> Result<Value, String> {
    let dir = log_directory();
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Value::Array(Vec::new()));
        }
        Err(error) => {
            return Err(format!("读取日志目录失败（{}）：{error}", dir.display()));
        }
    };

    // (修改时间毫秒, 文件名, 返回行)；先收集再排序，避免边遍历边插队。
    let mut rows: Vec<(u64, String, Value)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        // 只收普通文件；子目录与符号链接不参与列表。
        let metadata = match entry.metadata() {
            Ok(metadata) if metadata.is_file() => metadata,
            _ => continue,
        };
        let is_log = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case(LOG_EXTENSION));
        if !is_log {
            continue;
        }
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            // 非 UTF-8 文件名无法经 JSON 原样回传，跳过。
            continue;
        };
        let modified_ms = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_millis() as u64)
            .unwrap_or(0);
        let row = json!({
            "name": name,
            "size": metadata.len(),
            "modifiedMs": modified_ms,
        });
        rows.push((modified_ms, name.to_string(), row));
    }

    // 最新的文件排最前；同一毫秒按文件名倒序，保证顺序稳定。
    rows.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| right.1.cmp(&left.1)));
    Ok(Value::Array(rows.into_iter().map(|(_, _, row)| row).collect()))
}

/// 从 `offset` 开始增量读取一个日志文件。
///
/// 返回 `{ text, nextOffset, size, truncated, reset }`：
/// - `text`：本次读到的文本，按 UTF-8 有损解码，半行不丢；
/// - `nextOffset`：下次轮询应传入的偏移；`reset = true` 时为 0；
/// - `size`：读取时刻的文件大小；
/// - `truncated`：本次读完后文件还有剩余（前端可立即再拉一次）；
/// - `reset`：文件被覆盖回卷导致 `offset > size`，前端应清屏重读。
#[tauri::command]
pub async fn logs_tail(
    file_name: String,
    offset: u64,
    max_bytes: Option<u64>,
) -> Result<Value, String> {
    run_blocking(move || logs_tail_blocking(file_name, offset, max_bytes)).await
}

/// `logs_tail` 的同步实现，只在阻塞线程池中运行。
fn logs_tail_blocking(
    file_name: String,
    offset: u64,
    max_bytes: Option<u64>,
) -> Result<Value, String> {
    let name = sanitize_file_name(&file_name)?;
    let dir = log_directory();
    let path = dir.join(&name);

    let metadata = fs::metadata(&path)
        .map_err(|error| format!("日志文件不存在或不可读（{}）：{error}", path.display()))?;
    if !metadata.is_file() {
        return Err(format!("目标不是普通文件：{name}"));
    }
    let size = metadata.len();

    // 文件被环形覆盖截断：旧偏移已越界，通知前端从头重来。
    if is_reset_needed(size, offset) {
        return Ok(json!({
            "text": "",
            "nextOffset": 0,
            "size": size,
            "truncated": false,
            "reset": true,
        }));
    }

    let limit = max_bytes.unwrap_or(DEFAULT_TAIL_BYTES).clamp(MIN_TAIL_BYTES, MAX_TAIL_BYTES);
    let mut file = fs::File::open(&path)
        .map_err(|error| format!("打开日志文件失败（{}）：{error}", path.display()))?;
    file.seek(SeekFrom::Start(offset))
        .map_err(|error| format!("定位日志文件失败（{}）：{error}", path.display()))?;
    let mut buffer: Vec<u8> = Vec::new();
    file.take(limit)
        .read_to_end(&mut buffer)
        .map_err(|error| format!("读取日志文件失败（{}）：{error}", path.display()))?;

    let read_bytes = buffer.len() as u64;
    let next_offset = offset.saturating_add(read_bytes);
    Ok(json!({
        "text": String::from_utf8_lossy(&buffer),
        "nextOffset": next_offset,
        "size": size,
        "truncated": next_offset < size,
        "reset": false,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 合法文件名原样通过，扩展名大小写不敏感。
    #[test]
    fn accepts_plain_log_names() {
        assert_eq!(
            sanitize_file_name("SmartLink-20260101120000-12345.01.log")
                .expect("标准日志名应被接受"),
            "SmartLink-20260101120000-12345.01.log"
        );
        assert!(sanitize_file_name("agent.LOG").is_ok());
    }

    /// 路径穿越、空名、非 .log 一律拒绝。
    #[test]
    fn rejects_traversal_and_other_extensions() {
        assert!(sanitize_file_name("").is_err());
        assert!(sanitize_file_name(".").is_err());
        assert!(sanitize_file_name("..").is_err());
        assert!(sanitize_file_name("../smartlink.log").is_err());
        assert!(sanitize_file_name("..\\smartlink.log").is_err());
        assert!(sanitize_file_name("logs/smartlink.log").is_err());
        assert!(sanitize_file_name("notes.txt").is_err());
        assert!(sanitize_file_name("no-extension").is_err());
    }

    /// 偏移越界（文件被覆盖回卷）与正常偏移的判定。
    #[test]
    fn reset_only_when_offset_passes_size() {
        assert!(!is_reset_needed(100, 0));
        assert!(!is_reset_needed(100, 100));
        assert!(is_reset_needed(100, 101));
    }
}
