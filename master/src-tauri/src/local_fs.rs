//! 本地文件系统命令：为「文件传输」页提供本地目录浏览、读取上传内容、写入下载内容。
//!
//! 为什么放在 Rust 侧：Tauri 前端没有浏览器文件系统权限，且上传/下载需要在
//! 用户选定的绝对路径上落盘，不能依赖 <input type="file"> 的沙箱句柄。
//! 这里只暴露三个窄接口（列目录 / 读文件为 base64 / 写 base64 为文件），
//! 不做递归遍历，也不接受通配符，避免误操作范围扩散。
//!
//! 安全边界：所有路径都来自用户在界面里显式输入或点击的目录项；
//! 文件名统一经过 `sanitize_download_name` 清洗，同名文件自动追加序号，
//! 绝不覆盖已有文件。
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::Serialize;

use crate::api::{dedupe_path, sanitize_download_name};

/// 单次上传读取上限：32 MiB。
///
/// 上传内容要经 base64 塞进 JSON 再走 IPC，过大的文件会让 WebView2 与
/// teamserver 的请求体同时膨胀；超过上限时明确报错，提示用户改用其它通道。
const MAX_UPLOAD_BYTES: u64 = 32 * 1024 * 1024;

/// 流式上传单块大小：4 MiB。
///
/// 分块上传不再受 MAX_UPLOAD_BYTES 限制，但单块仍要控制体积：
/// 4 MiB 原文经 base64 后约 5.3 MiB，WebView2 IPC 与 teamserver 请求体都能从容处理。
pub const UPLOAD_CHUNK_BYTES: u64 = 4 * 1024 * 1024;

/// 字节到 MiB 的换算基数，仅用于错误文案。
const BYTES_PER_MIB: u64 = 1024 * 1024;

/// 本地目录项。字段名转成 camelCase 以匹配 TypeScript 习惯。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalEntry {
    /// 文件或目录名（不含路径）。
    pub name: String,
    /// 完整绝对路径，供前端直接回传。
    pub path: String,
    /// true=目录，false=文件。
    pub is_dir: bool,
    /// 文件字节数；目录固定为 0。
    pub size: u64,
    /// 最后修改时间（Unix 毫秒）；取不到时为 null。
    pub modified_ms: Option<u64>,
}

/// 一次目录读取的结果。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalListing {
    /// 实际读取的绝对路径（已规范化）。
    pub path: String,
    /// 上一级目录；已是根目录时为 null。
    pub parent: Option<String>,
    /// 目录项，目录在前、文件在后，同类按名称不区分大小写排序。
    pub entries: Vec<LocalEntry>,
}

/// 本地文件读取结果，供上传接口使用。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalFilePayload {
    /// 文件名（不含路径）。
    pub name: String,
    /// 原始字节数。
    pub size: u64,
    /// 文件内容的 base64 文本。
    pub content: String,
}

/// 去掉 Windows 规范化路径前缀 `\\?\`，让界面显示成用户熟悉的 `C:\...`。
fn display_path(path: &Path) -> String {
    let text = path.display().to_string();
    text.strip_prefix(r"\\?\").unwrap_or(&text).to_string()
}

/// 把用户输入的 `C:` 补成 `C:\`，避免 Windows 把它解释成「C 盘当前目录」。
fn normalize_drive_root(input: &str) -> String {
    let bytes = input.as_bytes();
    if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return format!("{input}\\");
    }
    input.to_string()
}

/// 取默认起始目录：优先用户主目录，其次当前工作目录。
fn default_local_root() -> PathBuf {
    if let Some(home) = std::env::var_os("USERPROFILE") {
        let path = PathBuf::from(home);
        if path.is_dir() {
            return path;
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        let path = PathBuf::from(home);
        if path.is_dir() {
            return path;
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// 解析并规范化用户给定的目录。
fn resolve_dir(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    let candidate = if trimmed.is_empty() {
        default_local_root()
    } else {
        PathBuf::from(normalize_drive_root(trimmed))
    };
    let resolved = std::fs::canonicalize(&candidate)
        .map_err(|error| format!("无法访问目录 {}：{error}", display_path(&candidate)))?;
    let metadata = std::fs::metadata(&resolved)
        .map_err(|error| format!("无法读取目录属性 {}：{error}", display_path(&resolved)))?;
    if !metadata.is_dir() {
        return Err(format!("{} 不是目录", display_path(&resolved)));
    }
    Ok(resolved)
}

/// 读取最后修改时间并转成 Unix 毫秒；平台不支持时返回 None。
fn modified_millis(metadata: &std::fs::Metadata) -> Option<u64> {
    let modified = metadata.modified().ok()?;
    let elapsed = modified.duration_since(UNIX_EPOCH).ok()?;
    Some(u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
}

/// 列出本地目录内容。
///
/// `path` 为空或 null 时从用户主目录开始，便于首次进入页面就有内容可看。
#[tauri::command]
pub async fn local_list(path: Option<String>) -> Result<LocalListing, String> {
    let dir = resolve_dir(path.as_deref().unwrap_or(""))?;
    let read_dir = std::fs::read_dir(&dir)
        .map_err(|error| format!("无法读取目录 {}：{error}", display_path(&dir)))?;

    let mut entries = Vec::new();
    for item in read_dir {
        // 单个目录项读取失败（权限/竞态删除）不应让整页失败，跳过即可。
        let Ok(item) = item else { continue };
        let Ok(file_type) = item.file_type() else { continue };
        let metadata = item.metadata().ok();
        let name = item.file_name().to_string_lossy().to_string();
        let is_dir = file_type.is_dir();
        entries.push(LocalEntry {
            name,
            path: display_path(&item.path()),
            is_dir,
            size: if is_dir { 0 } else { metadata.as_ref().map_or(0, std::fs::Metadata::len) },
            modified_ms: metadata.as_ref().and_then(modified_millis),
        });
    }

    // 目录优先；同类按名称排序，保证每次刷新顺序稳定。
    entries.sort_by(|left, right| {
        right
            .is_dir
            .cmp(&left.is_dir)
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
    });

    let parent = dir.parent().map(display_path);
    Ok(LocalListing { path: display_path(&dir), parent, entries })
}

/// 读取本地文件并编码为 base64，供 `POST /agents/{id}/upload` 使用。
#[tauri::command]
pub async fn local_read_base64(path: String) -> Result<LocalFilePayload, String> {
    let candidate = PathBuf::from(path.trim());
    let metadata = std::fs::metadata(&candidate)
        .map_err(|error| format!("无法读取文件 {}：{error}", display_path(&candidate)))?;
    if !metadata.is_file() {
        return Err(format!("{} 不是普通文件", display_path(&candidate)));
    }
    if metadata.len() > MAX_UPLOAD_BYTES {
        return Err(format!(
            "文件大小 {} MiB 超过单次上传上限 {} MiB",
            metadata.len().div_ceil(BYTES_PER_MIB),
            MAX_UPLOAD_BYTES / BYTES_PER_MIB
        ));
    }
    let bytes = std::fs::read(&candidate)
        .map_err(|error| format!("读取文件失败 {}：{error}", display_path(&candidate)))?;
    let name = candidate
        .file_name()
        .map(|value| value.to_string_lossy().to_string())
        .unwrap_or_else(|| "upload.bin".to_string());
    Ok(LocalFilePayload {
        name,
        size: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
        content: BASE64.encode(bytes),
    })
}

/// 把 base64 内容写入本地目录，返回实际落盘的绝对路径。
///
/// 文件名会清洗非法字符；同名文件自动变成 `name (1).ext`，不覆盖用户文件。
#[tauri::command]
pub async fn local_write_base64(
    dir: String,
    filename: String,
    content: String,
) -> Result<String, String> {
    let directory = resolve_dir(&dir)?;
    let bytes = BASE64
        .decode(content.as_bytes())
        .map_err(|error| format!("下载内容不是合法 base64：{error}"))?;
    let safe_name = sanitize_download_name(&filename);
    let target = dedupe_path(&directory, &safe_name)?;
    std::fs::write(&target, &bytes)
        .map_err(|error| format!("写入文件失败 {}：{error}", display_path(&target)))?;
    Ok(display_path(&target))
}


/// 本地文件元信息，供流式上传开始前确认大小与文件名。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalFileStat {
    /// 文件名（不含路径）。
    pub name: String,
    /// 完整绝对路径。
    pub path: String,
    /// 文件字节数。
    pub size: u64,
}

/// 一次分块读取的结果。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalFileChunk {
    /// 本块在文件中的起始偏移（字节）。
    pub offset: u64,
    /// 本块内容的 base64 文本。
    pub data: String,
    /// true=已读到文件末尾，后续不应再请求下一块。
    pub eof: bool,
}

/// 读取本地文件元信息（大小 / 名称 / 路径）。
///
/// 流式上传需要先知道总字节数，才能计算分块数量并展示总进度；
/// 这里只读 metadata，不把文件内容载入内存。
#[tauri::command]
pub async fn local_file_stat(path: String) -> Result<LocalFileStat, String> {
    let candidate = PathBuf::from(path.trim());
    let metadata = std::fs::metadata(&candidate)
        .map_err(|error| format!("无法读取文件 {}：{error}", display_path(&candidate)))?;
    if !metadata.is_file() {
        return Err(format!("{} 不是普通文件", display_path(&candidate)));
    }
    let name = candidate
        .file_name()
        .map(|value| value.to_string_lossy().to_string())
        .unwrap_or_else(|| "upload.bin".to_string());
    Ok(LocalFileStat { name, path: display_path(&candidate), size: metadata.len() })
}

/// 按偏移读取本地文件的一块内容，供流式上传使用。
///
/// 约束：
/// - `offset` 不得超过文件长度；
/// - `length` 必须在 1..=`UPLOAD_CHUNK_BYTES` 之间，避免单次 IPC 体积失控；
/// - 返回的 `eof` 表示本块是否已覆盖到文件末尾。
#[tauri::command]
pub async fn local_read_chunk(
    path: String,
    offset: u64,
    length: u64,
) -> Result<LocalFileChunk, String> {
    if length == 0 || length > UPLOAD_CHUNK_BYTES {
        return Err(format!(
            "分块长度必须在 1..={} 字节之间，实际 {length}",
            UPLOAD_CHUNK_BYTES
        ));
    }
    let candidate = PathBuf::from(path.trim());
    let metadata = std::fs::metadata(&candidate)
        .map_err(|error| format!("无法读取文件 {}：{error}", display_path(&candidate)))?;
    if !metadata.is_file() {
        return Err(format!("{} 不是普通文件", display_path(&candidate)));
    }
    let total = metadata.len();
    if offset > total {
        return Err(format!("分块偏移 {offset} 超过文件长度 {total}"));
    }
    let mut file = std::fs::File::open(&candidate)
        .map_err(|error| format!("打开文件失败 {}：{error}", display_path(&candidate)))?;
    file.seek(SeekFrom::Start(offset))
        .map_err(|error| format!("定位文件偏移失败 {}：{error}", display_path(&candidate)))?;
    let remaining = total.saturating_sub(offset);
    let want = remaining.min(length);
    let mut buffer = Vec::with_capacity(usize::try_from(want).unwrap_or(0));
    file.take(want)
        .read_to_end(&mut buffer)
        .map_err(|error| format!("读取文件失败 {}：{error}", display_path(&candidate)))?;
    let read = u64::try_from(buffer.len()).unwrap_or(u64::MAX);
    Ok(LocalFileChunk {
        offset,
        data: BASE64.encode(buffer),
        eof: offset.saturating_add(read) >= total,
    })
}