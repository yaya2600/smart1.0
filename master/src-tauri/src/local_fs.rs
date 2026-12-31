//! 本地文件系统命令：为「文件传输」页提供本地目录浏览、文件元信息查询与安全白名单校验。
//!
//! 文件上传与下载已改为 Rust 进程内直接流式读写原始字节（零 Base64、文件字节不经过 WebView）；
//! 本模块保留目录列举与 `local_file_stat`，并向同进程命令提供白名单校验后的直接读盘与目录解析。
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

/// 单次上传读取上限：32 MiB。
const MAX_UPLOAD_BYTES: u64 = 32 * 1024 * 1024;

/// 字节到 MiB 的换算基数，仅用于错误文案。
const BYTES_PER_MIB: u64 = 1024 * 1024;

/// 允许访问的根目录配置文件：与 `connection.json` 同目录，只能由本机用户手工编辑。
///
/// 为什么用「用户手工维护的白名单」而不是前端可调用的「添加根目录」命令：
/// 后者等于把边界交给 WebView，任何前端注入都能先加一个根再读文件，
/// 白名单就形同虚设。配置文件位于应用数据目录，前端没有该目录写权限，
/// 因此前端无法自行扩大范围。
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

/// 读取用户手工配置的白名单根目录；未配置（文件不存在或为空列表）时返回 `None`，
/// 表示单机单用户桌面工具放行本机任意可访问路径，不再阻断切换到其它盘符。
///
/// 一旦白名单文件存在但读取/解析失败，或配置了路径却没有任何可用目录，一律返回 `Err`
/// （Fail-Closed），避免配置损坏时静默退化成全盘放行。
fn configured_allowed_roots(app: &AppHandle) -> Result<Option<Vec<PathBuf>>, String> {
    let Some(path) = allowed_roots_path(app) else {
        return Ok(None);
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            tracing::warn!("读取 {} 失败，拒绝访问本机文件", path.display());
            return Err(format!("读取白名单配置 {} 失败，已拒绝访问：{error}", path.display()));
        }
    };
    let parsed = match serde_json::from_str::<AllowedRootsFile>(&text) {
        Ok(file) => file,
        Err(error) => {
            tracing::warn!("{} 解析失败，拒绝访问本机文件", path.display());
            return Err(format!("白名单配置 {} 解析失败，已拒绝访问：{error}", path.display()));
        }
    };
    if parsed.roots.is_empty() {
        return Ok(None);
    }
    let mut roots = Vec::with_capacity(parsed.roots.len());
    for candidate in parsed.roots {
        if let Ok(resolved) = std::fs::canonicalize(&candidate)
            && resolved.is_dir()
        {
            roots.push(resolved);
        }
    }
    if roots.is_empty() {
        return Err(format!(
            "白名单配置 {} 不包含任何可用的目录，已拒绝访问本机文件",
            path.display()
        ));
    }
    Ok(Some(roots))
}

/// 校验目标路径是否落在可选的用户白名单根内；未配置白名单文件时放行本机路径。
fn ensure_allowed(app: &AppHandle, target: &Path) -> Result<(), String> {
    let Some(roots) = configured_allowed_roots(app)? else {
        return Ok(());
    };
    if roots.iter().any(|root| target.starts_with(root)) {
        return Ok(());
    }
    let hint = allowed_roots_path(app)
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "应用数据目录".to_string());
    Err(format!(
        "路径 {} 不在 {hint} 配置的允许根目录范围内；如需访问其它位置，请编辑或删除该白名单文件。",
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

/// 将阻塞的本地文件 I/O 移入 Tokio blocking 线程池（P2-2），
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

/// 供进程内命令校验目标目录是否落在白名单根目录内并返回规范化路径。
pub(crate) async fn resolve_allowed_dir(app: AppHandle, dir: String) -> Result<PathBuf, String> {
    run_blocking_fs(move || resolve_dir(&app, &dir)).await
}

/// 供进程内上传命令在白名单校验后直接读取本地文件原始字节（零 Base64）。
pub(crate) async fn read_allowed_file_bytes(
    app: AppHandle,
    path: String,
) -> Result<Vec<u8>, String> {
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
        std::fs::read(&candidate)
            .map_err(|error| format!("读取文件失败 {}：{error}", display_path(&candidate)))
    })
    .await
}

/// 供进程内 SFTP 上传/下载复用白名单校验并返回规范化后的本地路径。
///
/// `must_exist = true`（上传）时要求源文件已存在且为普通文件；
/// `must_exist = false`（下载落盘）时目标文件可以尚不存在，改为规范化其父目录后再校验。
pub(crate) async fn resolve_allowed_local_file(
    app: AppHandle,
    path: String,
    must_exist: bool,
) -> Result<PathBuf, String> {
    run_blocking_fs(move || {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return Err("本地文件路径不能为空".to_owned());
        }
        let raw = PathBuf::from(normalize_drive_root(trimmed));
        if must_exist {
            let candidate = std::fs::canonicalize(&raw)
                .map_err(|error| format!("无法访问本地文件 {}：{error}", display_path(&raw)))?;
            ensure_allowed(&app, &candidate)?;
            let metadata = std::fs::metadata(&candidate)
                .map_err(|error| format!("无法读取文件 {}：{error}", display_path(&candidate)))?;
            if !metadata.is_file() {
                return Err(format!("{} 不是普通文件", display_path(&candidate)));
            }
            return Ok(candidate);
        }
        if raw.exists() {
            let candidate = std::fs::canonicalize(&raw)
                .map_err(|error| format!("无法访问本地文件 {}：{error}", display_path(&raw)))?;
            ensure_allowed(&app, &candidate)?;
            return Ok(candidate);
        }
        let file_name = raw
            .file_name()
            .ok_or_else(|| format!("本地文件路径缺少文件名：{}", display_path(&raw)))?;
        let parent = match raw.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        let canonical_parent = std::fs::canonicalize(parent)
            .map_err(|error| format!("无法访问本地目录 {}：{error}", display_path(parent)))?;
        let candidate = canonical_parent.join(file_name);
        ensure_allowed(&app, &candidate)?;
        Ok(candidate)
    })
    .await
}

/// 本地文件元信息，供上传前确认大小与文件名。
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

/// 读取本地文件元信息（大小 / 名称 / 路径），不把文件内容载入内存。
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
