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
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

use crate::fs_util::{dedupe_path, sanitize_download_name};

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

/// 允许访问的根目录配置文件：与 `connection.json` 同目录，只能由本机用户手工编辑。
///
/// 为什么用「用户手工维护的白名单」而不是前端可调用的「添加根目录」命令：
/// 后者等于把边界交给 WebView，任何前端注入都能先加一个根再读文件，
/// 白名单就形同虚设。配置文件位于应用数据目录，`local_write_base64`
/// 又没有该目录的写权限，因此前端无法自行扩大范围。
const ALLOWED_ROOTS_FILE_NAME: &str = "local_fs_roots.json";

/// 配置文件结构：`{"roots": ["C:\\Users\\me\\Downloads"]}`。
#[derive(Debug, Deserialize)]
struct AllowedRootsFile {
    /// 允许浏览与读写的根目录绝对路径列表。
    pub roots: Vec<String>,
}

/// 应用数据目录（与 connection.json 同目录）。
fn app_data_dir(app: &AppHandle) -> Option<PathBuf> {
    app.path().app_data_dir().ok()
}

/// 允许根目录配置文件路径；用于错误文案与排障。
fn allowed_roots_path(app: &AppHandle) -> Option<PathBuf> {
    app_data_dir(app).map(|dir| dir.join(ALLOWED_ROOTS_FILE_NAME))
}

/// 默认允许根：用户主目录、系统临时目录、当前工作目录。
///
/// 不默认放开整块磁盘：任意前端注入都能读 `C:\` 就等于没有白名单。
fn default_allowed_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for key in ["USERPROFILE", "HOME"] {
        if let Some(value) = std::env::var_os(key) {
            roots.push(PathBuf::from(value));
        }
    }
    roots.push(std::env::temp_dir());
    if let Ok(cwd) = std::env::current_dir() {
        roots.push(cwd);
    }
    roots
}

/// 读取允许根：配置文件优先，缺失或解析失败时回落到默认根。
///
/// 所有候选路径都做 `canonicalize`，目录不存在或不是目录的条目直接丢弃，
/// 保证后续 `starts_with` 比较的是同一形态的绝对路径。
fn allowed_roots(app: &AppHandle) -> Vec<PathBuf> {
    let mut configured: Vec<PathBuf> = Vec::new();
    if let Some(path) = allowed_roots_path(app) {
        match std::fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<AllowedRootsFile>(&text) {
                Ok(file) => configured = file.roots.into_iter().map(PathBuf::from).collect(),
                Err(error) => {
                    tracing::warn!("{} 解析失败，改用默认允许根：{error}", path.display());
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => tracing::warn!("读取 {} 失败：{error}", path.display()),
        }
    }
    let candidates = if configured.is_empty() { default_allowed_roots() } else { configured };
    let mut roots = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        if let Ok(resolved) = std::fs::canonicalize(&candidate)
            && resolved.is_dir()
        {
            roots.push(resolved);
        }
    }
    roots
}

/// 校验目标路径是否落在允许根内。
///
/// 调用前必须已 `canonicalize`：只有解析掉 `..`、符号链接与 8.3 短名之后，
/// `starts_with` 才是可靠的包含判断（否则 `C:\Users\me\..\Windows`
/// 这类路径能绕过前缀比较）。
fn ensure_allowed(app: &AppHandle, target: &Path) -> Result<(), String> {
    let roots = allowed_roots(app);
    if roots.iter().any(|root| target.starts_with(root)) {
        return Ok(());
    }
    let hint = allowed_roots_path(app)
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "应用数据目录".to_string());
    Err(format!(
        "路径 {} 不在允许范围内。master 只允许访问用户主目录、系统临时目录，\
         以及 {hint} 中列出的根目录；如需访问其它位置，请编辑该文件，\
         例如 {{\"roots\": [\"D:\\\\work\"]}}。",
        display_path(target)
    ))
}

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

/// 解析并规范化用户给定的目录，并校验其落在允许根内。
fn resolve_dir(app: &AppHandle, raw: &str) -> Result<PathBuf, String> {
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
    ensure_allowed(app, &resolved)?;
    Ok(resolved)
}

/// 读取最后修改时间并转成 Unix 毫秒；平台不支持时返回 None。
fn modified_millis(metadata: &std::fs::Metadata) -> Option<u64> {
    let modified = metadata.modified().ok()?;
    let elapsed = modified.duration_since(UNIX_EPOCH).ok()?;
    Some(u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
}

/// 将阻塞的本地文件 I/O 与 Base64 编解码移入 Tokio blocking 线程池（P2-2），
/// 防止大文件或慢盘卡住主异步运行时。
async fn run_blocking_fs<T, F>(task: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(task)
        .await
        .map_err(|error| format!("本地文件任务异常中止：{error}"))?
}

/// 列出本地目录内容。
///
/// `path` 为空或 null 时从用户主目录开始，便于首次进入页面就有内容可看。
#[tauri::command]
pub async fn local_list(app: AppHandle, path: Option<String>) -> Result<LocalListing, String> {
    run_blocking_fs(move || {
        let dir = resolve_dir(&app, path.as_deref().unwrap_or(""))?;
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

        // 上一级若已在允许范围之外就不提供：避免界面把用户引到一个必然报错的路径。
        let parent =
            dir.parent().filter(|path| ensure_allowed(&app, path).is_ok()).map(display_path);
        Ok(LocalListing { path: display_path(&dir), parent, entries })
    })
    .await
}

/// 读取本地文件并编码为 base64，供 `POST /agents/{id}/upload` 使用。
#[tauri::command]
pub async fn local_read_base64(app: AppHandle, path: String) -> Result<LocalFilePayload, String> {
    run_blocking_fs(move || {
        let candidate = std::fs::canonicalize(path.trim())
            .map_err(|error| format!("无法访问文件 {}：{error}", path.trim()))?;
        ensure_allowed(&app, &candidate)?;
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
    })
    .await
}

/// 把 base64 内容写入本地目录，返回实际落盘的绝对路径。
///
/// 文件名会清洗非法字符；同名文件自动变成 `name (1).ext`，不覆盖用户文件。
#[tauri::command]
pub async fn local_write_base64(
    app: AppHandle,
    dir: String,
    filename: String,
    content: String,
) -> Result<String, String> {
    run_blocking_fs(move || {
        let directory = resolve_dir(&app, &dir)?;
        let bytes = BASE64
            .decode(content.as_bytes())
            .map_err(|error| format!("下载内容不是合法 base64：{error}"))?;
        let safe_name = sanitize_download_name(&filename);
        let target = dedupe_path(&directory, &safe_name)?;
        std::fs::write(&target, &bytes)
            .map_err(|error| format!("写入文件失败 {}：{error}", display_path(&target)))?;
        Ok(display_path(&target))
    })
    .await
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
pub async fn local_file_stat(app: AppHandle, path: String) -> Result<LocalFileStat, String> {
    run_blocking_fs(move || {
        let candidate = std::fs::canonicalize(path.trim())
            .map_err(|error| format!("无法访问文件 {}：{error}", path.trim()))?;
        ensure_allowed(&app, &candidate)?;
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
    })
    .await
}

/// 按偏移读取本地文件的一块内容，供流式上传使用。
///
/// 约束：
/// - `offset` 不得超过文件长度；
/// - `length` 必须在 1..=`UPLOAD_CHUNK_BYTES` 之间，避免单次 IPC 体积失控；
/// - 返回的 `eof` 表示本块是否已覆盖到文件末尾。
#[tauri::command]
pub async fn local_read_chunk(
    app: AppHandle,
    path: String,
    offset: u64,
    length: u64,
) -> Result<LocalFileChunk, String> {
    if length == 0 || length > UPLOAD_CHUNK_BYTES {
        return Err(format!("分块长度必须在 1..={} 字节之间，实际 {length}", UPLOAD_CHUNK_BYTES));
    }
    run_blocking_fs(move || {
        let candidate = std::fs::canonicalize(path.trim())
            .map_err(|error| format!("无法访问文件 {}：{error}", path.trim()))?;
        ensure_allowed(&app, &candidate)?;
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
    })
    .await
}
