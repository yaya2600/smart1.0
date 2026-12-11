//! RDP 文件剪贴板（`FileGroupDescriptorW` / `FileContents*`）本地文件枚举、应答与远端文件暂存下载。
//!
//! 为什么从 `clipboard.rs` 独立拆出：文本剪贴板是同步内存状态机，而文件剪贴板涉及
//! 递归目录扫描、Windows FILETIME 换算、分块随机读盘、路径穿越/保留设备名防御以及
//! 远端文件流式落盘暂存，单独成模块后两边都控制在 300 行以内，易于单测与审计。

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ironrdp_cliprdr::is_windows_device_name;
use ironrdp_cliprdr::pdu::{
    ClipboardFileAttributes, FileContentsFlags, FileContentsRequest, FileContentsResponse,
    FileDescriptor,
};
use tracing::{debug, info, warn};

use crate::remote::REMOTE_LOG_TARGET;

/// Unix 纪元（1970-01-01）相对 Windows FILETIME 纪元（1601-01-01）的秒偏移。
const WINDOWS_EPOCH_OFFSET_SECS: u64 = 11_644_473_600;
/// Windows FILETIME 每秒对应的 100 纳秒刻度数。
const FILETIME_TICKS_PER_SEC: u64 = 10_000_000;
/// `[MS-RDPECLIP]` 2.2.5.2.3.1 `cFileName` 最大有效 UTF-16 码元数（260 槽位减末尾 NUL）。
const MAX_WIRE_FILENAME_UNITS: usize = 259;

/// 本地 → 远端单次文件剪贴板最多展开的条目数（含目录与子文件）。
const MAX_LOCAL_CLIP_FILES: usize = 4_096;
/// 本地目录递归展开最大深度，防止异常深层目录拖慢会话线程。
const MAX_LOCAL_DIR_DEPTH: usize = 32;
/// 应答远端 `RANGE` 请求时单块最大读取字节数（4 MiB），防止恶意远端一次性请求数 GB 撑爆内存。
const MAX_SERVE_CHUNK_BYTES: usize = 4 * 1024 * 1024;

/// 远端 → 本地单次文件剪贴板最多接受的条目数。
const MAX_REMOTE_CLIP_FILES: usize = 1_024;
/// 远端 → 本地单次文件剪贴板累计下载字节上限（512 MiB），防止误复制大镜像把系统盘写满。
const MAX_REMOTE_CLIP_TOTAL_BYTES: u64 = 512 * 1024 * 1024;
/// 远端 → 本地单次 `RANGE` 拉取分块大小（256 KiB），兼顾吞吐与内存占用。
const REMOTE_DOWNLOAD_CHUNK_BYTES: u32 = 256 * 1024;
/// `SIZE` 请求按 `[MS-RDPECLIP]` 2.2.5.3 固定要求 `cbRequested = 8`。
const FILE_SIZE_REQUEST_BYTES: u32 = 8;

/// 暂存根目录名（落在系统 `%TEMP%` 下）。
const STAGING_ROOT_DIR: &str = "SmartLink-rdp-clip";
/// 历史暂存目录保留时长（2 小时）：既允许关闭 RDP 页签后立刻粘贴，又避免长期堆积。
const STAGING_RETENTION: Duration = Duration::from_secs(2 * 3_600);

/// 一条已扫描就绪、可供远端按索引拉取的本地剪贴板文件/目录条目。
#[derive(Debug, Clone)]
pub(super) struct LocalClipFile {
    /// 按 `[MS-RDPECLIP]` 填好的文件描述符（`name` / `relative_path` / 属性 / 大小 / 时间）。
    pub(super) descriptor: FileDescriptor,
    /// 本机真实磁盘路径；远端来取 `SIZE` / `RANGE` 时直接打开它读取。
    pub(super) disk_path: PathBuf,
    /// 是否为目录（目录不承载文件内容）。
    pub(super) is_dir: bool,
    /// 扫描时观测到的文件字节数；用作 `metadata()` 失败时的兜底。
    pub(super) size: u64,
}

/// 把 `SystemTime` 换算为 Windows FILETIME（1601-01-01 起算的 100ns 刻度）。
fn system_time_to_filetime(time: SystemTime) -> Option<u64> {
    let since_unix = time.duration_since(UNIX_EPOCH).ok()?;
    let secs = since_unix.as_secs().checked_add(WINDOWS_EPOCH_OFFSET_SECS)?;
    let ticks = secs.checked_mul(FILETIME_TICKS_PER_SEC)?;
    ticks.checked_add(u64::from(since_unix.subsec_nanos() / 100))
}

/// 计算 `FileDescriptor` 在线格式里的 `cFileName` UTF-16 码元长度。
fn wire_name_utf16_len(relative_path: Option<&str>, name: &str) -> usize {
    match relative_path {
        Some(rel) if !rel.is_empty() => {
            rel.encode_utf16().count() + 1 + name.encode_utf16().count()
        }
        _ => name.encode_utf16().count(),
    }
}

/// 递归扫描本地系统剪贴板给过来的路径列表，生成可供 `initiate_file_copy` 通告的条目表。
pub(super) fn build_local_file_entries(root_paths: &[String]) -> Vec<LocalClipFile> {
    let mut entries = Vec::new();
    let mut seen_roots = HashSet::new();

    for raw in root_paths {
        if entries.len() >= MAX_LOCAL_CLIP_FILES {
            warn!(
                target: REMOTE_LOG_TARGET,
                limit = MAX_LOCAL_CLIP_FILES,
                "RDP 本地剪贴板文件数量超出上限，截断后续条目"
            );
            break;
        }
        let path = PathBuf::from(raw);
        let Some(root_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if root_name.is_empty() || !seen_roots.insert(root_name.to_ascii_lowercase()) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            warn!(target: REMOTE_LOG_TARGET, path = %raw, "RDP 本地剪贴板路径不可访问，跳过");
            continue;
        };
        if meta.file_type().is_symlink() {
            debug!(target: REMOTE_LOG_TARGET, path = %raw, "RDP 本地剪贴板跳过符号链接");
            continue;
        }
        collect_entry(&path, None, root_name, &meta, 0, &mut entries);
    }
    entries
}

/// 递归收集单个文件或目录及其子项。
fn collect_entry(
    disk_path: &Path,
    relative_dir: Option<&str>,
    name: &str,
    meta: &fs::Metadata,
    depth: usize,
    out: &mut Vec<LocalClipFile>,
) {
    if out.len() >= MAX_LOCAL_CLIP_FILES || depth > MAX_LOCAL_DIR_DEPTH {
        return;
    }
    if wire_name_utf16_len(relative_dir, name) > MAX_WIRE_FILENAME_UNITS {
        warn!(
            target: REMOTE_LOG_TARGET,
            name,
            relative_dir = ?relative_dir,
            "RDP 本地剪贴板文件名超过 259 字符上限，已跳过"
        );
        return;
    }

    let is_dir = meta.is_dir();
    let size = if is_dir { 0 } else { meta.len() };
    let attrs =
        if is_dir { ClipboardFileAttributes::DIRECTORY } else { ClipboardFileAttributes::ARCHIVE };
    let mut descriptor = FileDescriptor::new(name).with_attributes(attrs);
    if !is_dir {
        descriptor = descriptor.with_file_size(size);
    }
    if let Ok(modified) = meta.modified()
        && let Some(ft) = system_time_to_filetime(modified)
    {
        descriptor = descriptor.with_last_write_time(ft);
    }
    if let Some(rel) = relative_dir {
        descriptor = descriptor.with_relative_path(rel);
    }

    out.push(LocalClipFile { descriptor, disk_path: disk_path.to_path_buf(), is_dir, size });

    if !is_dir || depth >= MAX_LOCAL_DIR_DEPTH {
        return;
    }

    let child_rel = match relative_dir {
        Some(rel) if !rel.is_empty() => format!("{rel}\\{name}"),
        _ => name.to_owned(),
    };
    let Ok(read_dir) = fs::read_dir(disk_path) else {
        return;
    };
    let mut children: Vec<PathBuf> = read_dir.filter_map(|e| e.ok().map(|d| d.path())).collect();
    children.sort();
    for child_path in children {
        if out.len() >= MAX_LOCAL_CLIP_FILES {
            break;
        }
        let Some(child_name) = child_path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Ok(child_meta) = fs::symlink_metadata(&child_path) else {
            continue;
        };
        if child_meta.file_type().is_symlink() {
            continue;
        }
        collect_entry(&child_path, Some(&child_rel), child_name, &child_meta, depth + 1, out);
    }
}

/// 按远端 `FileContentsRequest` 读取本地文件大小或字节区间，生成应答 PDU。
pub(super) fn serve_file_contents_request(
    entries: &[LocalClipFile],
    request: &FileContentsRequest,
) -> FileContentsResponse<'static> {
    let Ok(index) = usize::try_from(request.index) else {
        return FileContentsResponse::new_error(request.stream_id);
    };
    let Some(entry) = entries.get(index) else {
        return FileContentsResponse::new_error(request.stream_id);
    };
    if entry.is_dir {
        return FileContentsResponse::new_error(request.stream_id);
    }

    if request.flags.contains(FileContentsFlags::SIZE) {
        let size = fs::metadata(&entry.disk_path).map(|m| m.len()).unwrap_or(entry.size);
        return FileContentsResponse::new_size_response(request.stream_id, size);
    }

    if request.flags.contains(FileContentsFlags::RANGE) {
        let want = usize::try_from(request.requested_size)
            .unwrap_or(MAX_SERVE_CHUNK_BYTES)
            .min(MAX_SERVE_CHUNK_BYTES);
        if want == 0 {
            return FileContentsResponse::new_data_response(request.stream_id, Vec::new());
        }
        let Ok(mut file) = File::open(&entry.disk_path) else {
            warn!(
                target: REMOTE_LOG_TARGET,
                path = %entry.disk_path.display(),
                "RDP 文件剪贴板打开本地文件失败"
            );
            return FileContentsResponse::new_error(request.stream_id);
        };
        if file.seek(SeekFrom::Start(request.position)).is_err() {
            return FileContentsResponse::new_error(request.stream_id);
        }
        let mut buf = vec![0u8; want];
        let mut filled = 0usize;
        while filled < want {
            match file.read(&mut buf[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(error) => {
                    warn!(
                        target: REMOTE_LOG_TARGET,
                        path = %entry.disk_path.display(),
                        %error,
                        "RDP 文件剪贴板读取本地文件失败"
                    );
                    return FileContentsResponse::new_error(request.stream_id);
                }
            }
        }
        buf.truncate(filled);
        return FileContentsResponse::new_data_response(request.stream_id, buf);
    }

    FileContentsResponse::new_error(request.stream_id)
}

/// 校验并把远端 `FileDescriptor` 的相对路径拼进暂存根目录下，阻断路径穿越与 Windows 保留设备名。
pub(super) fn resolve_safe_staging_path(
    staging_root: &Path,
    descriptor: &FileDescriptor,
) -> Option<(PathBuf, String)> {
    let mut parts: Vec<String> = Vec::new();
    if let Some(rel) = descriptor.relative_path.as_deref() {
        for segment in rel.split(['\\', '/']) {
            if segment.is_empty() {
                continue;
            }
            if !is_safe_path_segment(segment) {
                return None;
            }
            parts.push(segment.to_owned());
        }
    }
    if descriptor.name.is_empty() || !is_safe_path_segment(&descriptor.name) {
        return None;
    }
    parts.push(descriptor.name.clone());

    let top_level = parts.first()?.clone();
    let mut full = staging_root.to_path_buf();
    for seg in &parts {
        full.push(seg);
    }
    Some((full, top_level))
}

/// 校验单个路径分量：禁止 `..`、`.`、盘符前缀、空串、控制字符与 Windows 保留设备名。
fn is_safe_path_segment(segment: &str) -> bool {
    if segment.is_empty()
        || segment == "."
        || segment == ".."
        || segment.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|', '\0'])
        || is_windows_device_name(segment)
    {
        return false;
    }
    let mut comps = Path::new(segment).components();
    matches!(comps.next(), Some(Component::Normal(_))) && comps.next().is_none()
}

/// 清理 `%TEMP%\SmartLink-rdp-clip` 下超过保留期的旧暂存目录。
pub(super) fn cleanup_stale_staging_dirs() {
    let root = staging_base_dir();
    let Ok(read_dir) = fs::read_dir(&root) else {
        return;
    };
    let now = SystemTime::now();
    for entry in read_dir.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        if now.duration_since(modified).unwrap_or(Duration::ZERO) >= STAGING_RETENTION {
            let _ = fs::remove_dir_all(&path);
        }
    }
}

/// 返回暂存根目录路径（`%TEMP%\SmartLink-rdp-clip`），在 Windows 上展开 8.3 短路径并去掉 `\\?\` 前缀。
///
/// 为什么不直接返回 `std::env::temp_dir()`：Windows 的 `%TEMP%` 常见为 `C:\Users\ADMINI~1\...`
/// 8.3 短路径；展开为规范长路径并去掉资源管理器不认的 `\\?\` 前缀后，既兼容 `CF_HDROP` 粘贴，
/// 也保证前后两次路径签名一致、不会触发回声循环。
fn staging_base_dir() -> PathBuf {
    normalize_long_path(std::env::temp_dir()).join(STAGING_ROOT_DIR)
}

/// 展开目录为规范长路径，并剥离 Windows `fs::canonicalize` 附带的 `\\?\` 逐字前缀。
fn normalize_long_path(path: PathBuf) -> PathBuf {
    let Ok(canonical) = fs::canonicalize(&path) else {
        return path;
    };
    strip_windows_verbatim_prefix(canonical)
}

/// 去掉 Windows `\\?\` / `\\?\UNC\` 逐字路径前缀，避免写入 `CF_HDROP` 时被资源管理器拒绝。
fn strip_windows_verbatim_prefix(path: PathBuf) -> PathBuf {
    let Some(raw) = path.to_str() else {
        return path;
    };
    if let Some(unc_rest) = raw.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{unc_rest}"))
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path
    }
}

/// 待下载的单个远端文件任务。
#[derive(Debug)]
struct PendingRemoteFile {
    /// 在远端 `PackedFileList` 中的索引（`lindex`）。
    index: i32,
    /// 本地暂存落盘目标路径。
    dest_path: PathBuf,
    /// 描述符里声称的字节数（仅用于上限预估，真实大小以 `SIZE` 应答为准）。
    declared_size: Option<u64>,
}

/// 当前正在拉取的单个远端文件状态。
#[derive(Debug)]
enum ActiveFilePhase {
    /// 已发 `SIZE` 请求，等待 8 字节大小应答。
    AwaitingSize { stream_id: u32, file: PendingRemoteFile },
    /// 正在按块拉取 `RANGE` 并流式写入本地文件。
    Downloading {
        stream_id: u32,
        file_index: i32,
        dest_path: PathBuf,
        writer: File,
        total_size: u64,
        offset: u64,
    },
}

/// 远端 → 本地分批文件剪贴板下载状态机（严格单文件串行，避免并发打爆虚拟通道）。
#[derive(Debug)]
pub(super) struct RemoteFileDownload {
    /// 本批暂存目录。
    staging_root: PathBuf,
    /// 本批对应的远端锁定 ID（若服务端协商了 `CAN_LOCK_CLIPDATA`）。
    clip_data_id: Option<u32>,
    /// 本批下载完成后要写入本机 `CF_HDROP` 的顶层路径（去重、保序）。
    top_level_paths: Vec<PathBuf>,
    /// 尚未开始拉取的普通文件队列。
    remaining: std::collections::VecDeque<PendingRemoteFile>,
    /// 当前在途文件。
    active: Option<ActiveFilePhase>,
    /// 本批累计已写入磁盘字节数。
    downloaded_bytes: u64,
    /// 本批成功落盘的条目数（含空目录与空文件）。
    completed_items: usize,
}

/// `RemoteFileDownload` 推进一步后的结果。
#[derive(Debug)]
pub(super) enum DownloadStep {
    /// 需要向远端发出下一条 `FileContentsRequest`。
    SendRequest(FileContentsRequest),
    /// 整批文件已下载完成，可写入本机系统剪贴板（顶层路径列表 + 总字节数）。
    Completed { paths: Vec<String>, total_bytes: u64 },
    /// 整批无可落盘条目或全部失败。
    Failed,
}

impl RemoteFileDownload {
    /// 收到远端 `FileGroupDescriptorW` 后建批：先建目录、过滤非法路径，再返回首步动作。
    pub(super) fn start(
        session_tag: u64,
        batch_seq: u64,
        files: &[FileDescriptor],
        clip_data_id: Option<u32>,
        next_stream_id: &mut u32,
    ) -> Result<(Self, DownloadStep), String> {
        let staging_root = staging_base_dir().join(format!("s{session_tag}-b{batch_seq}"));
        fs::create_dir_all(&staging_root).map_err(|error| format!("创建暂存目录失败: {error}"))?;

        let mut top_level_seen = HashSet::new();
        let mut top_level_paths = Vec::new();
        let mut remaining = std::collections::VecDeque::new();
        let mut completed_items = 0usize;

        for (idx, desc) in files.iter().take(MAX_REMOTE_CLIP_FILES).enumerate() {
            let Ok(lindex) = i32::try_from(idx) else {
                break;
            };
            let Some((dest_path, top_level)) = resolve_safe_staging_path(&staging_root, desc)
            else {
                warn!(
                    target: REMOTE_LOG_TARGET,
                    name = %desc.name,
                    rel = ?desc.relative_path,
                    "RDP 远端剪贴板文件路径不安全，已跳过"
                );
                continue;
            };
            if top_level_seen.insert(top_level.to_ascii_lowercase()) {
                top_level_paths.push(staging_root.join(&top_level));
            }
            let is_dir = desc
                .attributes
                .is_some_and(|attrs| attrs.contains(ClipboardFileAttributes::DIRECTORY));
            if is_dir {
                if let Err(error) = fs::create_dir_all(&dest_path) {
                    warn!(
                        target: REMOTE_LOG_TARGET,
                        path = %dest_path.display(),
                        %error,
                        "RDP 远端剪贴板创建暂存目录失败"
                    );
                } else {
                    completed_items += 1;
                }
            } else {
                remaining.push_back(PendingRemoteFile {
                    index: lindex,
                    dest_path,
                    declared_size: desc.file_size,
                });
            }
        }

        let mut download = Self {
            staging_root,
            clip_data_id,
            top_level_paths,
            remaining,
            active: None,
            downloaded_bytes: 0,
            completed_items,
        };
        let step = download.advance(next_stream_id);
        Ok((download, step))
    }

    /// 处理一条收到的 `FileContentsResponse`，返回下一步动作。
    pub(super) fn on_response(
        &mut self,
        response: &FileContentsResponse<'_>,
        next_stream_id: &mut u32,
    ) -> Option<DownloadStep> {
        let active = self.active.take()?;
        match active {
            ActiveFilePhase::AwaitingSize { stream_id, file } => {
                if response.stream_id() != stream_id {
                    self.active = Some(ActiveFilePhase::AwaitingSize { stream_id, file });
                    return None;
                }
                let size = if response.is_error() {
                    match file.declared_size {
                        Some(fallback) => fallback,
                        None => {
                            warn!(
                                target: REMOTE_LOG_TARGET,
                                index = file.index,
                                "RDP 远端剪贴板获取文件大小失败，跳过该文件"
                            );
                            return Some(self.advance(next_stream_id));
                        }
                    }
                } else {
                    match response.data_as_size() {
                        Ok(sz) => sz,
                        Err(_) => {
                            warn!(
                                target: REMOTE_LOG_TARGET,
                                index = file.index,
                                "RDP 远端剪贴板文件大小应答格式非法，跳过该文件"
                            );
                            return Some(self.advance(next_stream_id));
                        }
                    }
                };

                if self.downloaded_bytes.saturating_add(size) > MAX_REMOTE_CLIP_TOTAL_BYTES {
                    warn!(
                        target: REMOTE_LOG_TARGET,
                        size,
                        downloaded = self.downloaded_bytes,
                        limit = MAX_REMOTE_CLIP_TOTAL_BYTES,
                        "RDP 远端剪贴板文件总大小超过 512 MiB 上限，跳过该文件"
                    );
                    return Some(self.advance(next_stream_id));
                }

                if let Some(parent) = file.dest_path.parent()
                    && let Err(error) = fs::create_dir_all(parent)
                {
                    warn!(
                        target: REMOTE_LOG_TARGET,
                        path = %parent.display(),
                        %error,
                        "RDP 远端剪贴板创建父目录失败"
                    );
                    return Some(self.advance(next_stream_id));
                }

                let writer = match File::create(&file.dest_path) {
                    Ok(f) => f,
                    Err(error) => {
                        warn!(
                            target: REMOTE_LOG_TARGET,
                            path = %file.dest_path.display(),
                            %error,
                            "RDP 远端剪贴板创建暂存文件失败"
                        );
                        return Some(self.advance(next_stream_id));
                    }
                };

                if size == 0 {
                    // 空文件直接落盘完成，无需发 RANGE 请求。
                    self.completed_items += 1;
                    return Some(self.advance(next_stream_id));
                }

                let next_id = allocate_stream_id(next_stream_id);
                let chunk_len = u32::try_from(size.min(u64::from(REMOTE_DOWNLOAD_CHUNK_BYTES)))
                    .unwrap_or(REMOTE_DOWNLOAD_CHUNK_BYTES);
                let req = FileContentsRequest {
                    stream_id: next_id,
                    index: file.index,
                    flags: FileContentsFlags::RANGE,
                    position: 0,
                    requested_size: chunk_len,
                    data_id: self.clip_data_id,
                };
                self.active = Some(ActiveFilePhase::Downloading {
                    stream_id: next_id,
                    file_index: file.index,
                    dest_path: file.dest_path,
                    writer,
                    total_size: size,
                    offset: 0,
                });
                Some(DownloadStep::SendRequest(req))
            }
            ActiveFilePhase::Downloading {
                stream_id,
                file_index,
                dest_path,
                mut writer,
                total_size,
                mut offset,
            } => {
                if response.stream_id() != stream_id {
                    self.active = Some(ActiveFilePhase::Downloading {
                        stream_id,
                        file_index,
                        dest_path,
                        writer,
                        total_size,
                        offset,
                    });
                    return None;
                }
                if response.is_error() {
                    warn!(
                        target: REMOTE_LOG_TARGET,
                        file_index,
                        offset,
                        "RDP 远端剪贴板分块下载返回错误，丢弃残缺文件"
                    );
                    drop(writer);
                    let _ = fs::remove_file(&dest_path);
                    return Some(self.advance(next_stream_id));
                }
                let data = response.data();
                if data.is_empty() {
                    let _ = writer.flush();
                    drop(writer);
                    self.completed_items += 1;
                    return Some(self.advance(next_stream_id));
                }
                if let Err(error) = writer.write_all(data) {
                    warn!(
                        target: REMOTE_LOG_TARGET,
                        path = %dest_path.display(),
                        %error,
                        "RDP 远端剪贴板写入暂存文件失败"
                    );
                    drop(writer);
                    let _ = fs::remove_file(&dest_path);
                    return Some(self.advance(next_stream_id));
                }
                let written = data.len() as u64;
                offset = offset.saturating_add(written);
                self.downloaded_bytes = self.downloaded_bytes.saturating_add(written);

                if offset >= total_size || self.downloaded_bytes >= MAX_REMOTE_CLIP_TOTAL_BYTES {
                    let _ = writer.flush();
                    drop(writer);
                    self.completed_items += 1;
                    return Some(self.advance(next_stream_id));
                }

                let remaining_bytes = total_size.saturating_sub(offset);
                let chunk_len =
                    u32::try_from(remaining_bytes.min(u64::from(REMOTE_DOWNLOAD_CHUNK_BYTES)))
                        .unwrap_or(REMOTE_DOWNLOAD_CHUNK_BYTES);
                let next_id = allocate_stream_id(next_stream_id);
                let req = FileContentsRequest {
                    stream_id: next_id,
                    index: file_index,
                    flags: FileContentsFlags::RANGE,
                    position: offset,
                    requested_size: chunk_len,
                    data_id: self.clip_data_id,
                };
                self.active = Some(ActiveFilePhase::Downloading {
                    stream_id: next_id,
                    file_index,
                    dest_path,
                    writer,
                    total_size,
                    offset,
                });
                Some(DownloadStep::SendRequest(req))
            }
        }
    }

    /// 取消当前未完成下载并清理半成品暂存目录。
    pub(super) fn cancel(mut self) {
        self.active = None;
        let _ = fs::remove_dir_all(&self.staging_root);
    }

    /// 启动队列里的下一个文件，或在队列耗尽时汇总顶层路径返回完成态。
    fn advance(&mut self, next_stream_id: &mut u32) -> DownloadStep {
        if let Some(file) = self.remaining.pop_front() {
            let stream_id = allocate_stream_id(next_stream_id);
            let req = FileContentsRequest {
                stream_id,
                index: file.index,
                flags: FileContentsFlags::SIZE,
                position: 0,
                requested_size: FILE_SIZE_REQUEST_BYTES,
                data_id: self.clip_data_id,
            };
            self.active = Some(ActiveFilePhase::AwaitingSize { stream_id, file });
            return DownloadStep::SendRequest(req);
        }

        if self.completed_items == 0 {
            let _ = fs::remove_dir_all(&self.staging_root);
            return DownloadStep::Failed;
        }

        let paths: Vec<String> = self
            .top_level_paths
            .iter()
            .filter(|p| p.exists())
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        if paths.is_empty() {
            let _ = fs::remove_dir_all(&self.staging_root);
            return DownloadStep::Failed;
        }
        info!(
            target: REMOTE_LOG_TARGET,
            count = paths.len(),
            total_bytes = self.downloaded_bytes,
            staging = %self.staging_root.display(),
            "RDP 远端剪贴板文件已全部暂存完成"
        );
        DownloadStep::Completed { paths, total_bytes: self.downloaded_bytes }
    }
}

/// 分配一个非零递增的 `stream_id`。
fn allocate_stream_id(counter: &mut u32) -> u32 {
    *counter = counter.wrapping_add(1);
    if *counter == 0 {
        *counter = 1;
    }
    *counter
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_and_serve_local_files_and_directories() {
        let dir = tempfile::tempdir().expect("创建临时目录");
        let root_file = dir.path().join("hello.txt");
        fs::write(&root_file, b"hello world 12345").expect("写入测试文件");
        let sub_dir = dir.path().join("folder");
        fs::create_dir(&sub_dir).expect("建子目录");
        let nested_file = sub_dir.join("nested.bin");
        fs::write(&nested_file, b"abcdef").expect("写入嵌套文件");

        let entries = build_local_file_entries(&[
            root_file.to_string_lossy().into_owned(),
            sub_dir.to_string_lossy().into_owned(),
        ]);
        assert_eq!(entries.len(), 3, "应包含 1 根文件 + 1 目录 + 1 嵌套文件");
        assert_eq!(entries[0].descriptor.name, "hello.txt");
        assert_eq!(entries[0].descriptor.relative_path, None);
        assert_eq!(entries[0].descriptor.file_size, Some(17));
        assert!(entries[1].is_dir);
        assert_eq!(entries[1].descriptor.name, "folder");
        assert_eq!(entries[2].descriptor.name, "nested.bin");
        assert_eq!(entries[2].descriptor.relative_path.as_deref(), Some("folder"));

        // SIZE 请求
        let size_resp = serve_file_contents_request(
            &entries,
            &FileContentsRequest {
                stream_id: 1,
                index: 0,
                flags: FileContentsFlags::SIZE,
                position: 0,
                requested_size: FILE_SIZE_REQUEST_BYTES,
                data_id: None,
            },
        );
        assert!(!size_resp.is_error());
        assert_eq!(size_resp.data_as_size().unwrap(), 17);

        // RANGE 请求（偏移 6、长度 5 → "world"）
        let range_resp = serve_file_contents_request(
            &entries,
            &FileContentsRequest {
                stream_id: 2,
                index: 0,
                flags: FileContentsFlags::RANGE,
                position: 6,
                requested_size: 5,
                data_id: None,
            },
        );
        assert!(!range_resp.is_error());
        assert_eq!(range_resp.data(), b"world");

        // 目录请求应回错误
        let dir_resp = serve_file_contents_request(
            &entries,
            &FileContentsRequest {
                stream_id: 3,
                index: 1,
                flags: FileContentsFlags::SIZE,
                position: 0,
                requested_size: FILE_SIZE_REQUEST_BYTES,
                data_id: None,
            },
        );
        assert!(dir_resp.is_error());
    }

    #[test]
    fn resolve_safe_staging_path_blocks_traversal_and_reserved_names() {
        let root = Path::new("C:\\temp\\stage");
        let ok = FileDescriptor::new("report.txt").with_relative_path("docs\\2026");
        let (path, top) = resolve_safe_staging_path(root, &ok).expect("正常相对路径应通过");
        assert_eq!(top, "docs");
        assert_eq!(path, root.join("docs").join("2026").join("report.txt"));

        for bad in [
            FileDescriptor::new("CON"),
            FileDescriptor::new("nul.txt"),
            FileDescriptor::new(".."),
            FileDescriptor::new("a.txt").with_relative_path("..\\evil"),
            FileDescriptor::new("a:b.txt"),
        ] {
            assert!(
                resolve_safe_staging_path(root, &bad).is_none(),
                "危险路径 {:?} 必须被拒收",
                bad
            );
        }
    }

    #[test]
    fn remote_file_download_streams_chunks_and_reports_top_level_paths() {
        let mut stream_id = 0u32;
        let files = vec![
            FileDescriptor::new("pkg").with_attributes(ClipboardFileAttributes::DIRECTORY),
            FileDescriptor::new("a.txt")
                .with_relative_path("pkg")
                .with_attributes(ClipboardFileAttributes::ARCHIVE)
                .with_file_size(10),
        ];
        let (mut dl, first) =
            RemoteFileDownload::start(99999, 1, &files, Some(7), &mut stream_id).expect("建批");
        let req1 = match first {
            DownloadStep::SendRequest(req) => req,
            other => panic!("期望 SIZE 请求，实际 {:?}", other),
        };
        assert!(req1.flags.contains(FileContentsFlags::SIZE));
        assert_eq!(req1.index, 1);
        assert_eq!(req1.data_id, Some(7));

        let step2 = dl
            .on_response(
                &FileContentsResponse::new_size_response(req1.stream_id, 10),
                &mut stream_id,
            )
            .expect("应返回 RANGE 请求");
        let req2 = match step2 {
            DownloadStep::SendRequest(req) => req,
            other => panic!("期望 RANGE 请求，实际 {:?}", other),
        };
        assert!(req2.flags.contains(FileContentsFlags::RANGE));
        assert_eq!(req2.position, 0);
        assert_eq!(req2.requested_size, 10);

        let step3 = dl
            .on_response(
                &FileContentsResponse::new_data_response(req2.stream_id, b"0123456789".to_vec()),
                &mut stream_id,
            )
            .expect("应返回完成");
        match step3 {
            DownloadStep::Completed { paths, total_bytes } => {
                assert_eq!(total_bytes, 10);
                assert_eq!(paths.len(), 1, "只应返回顶层目录 pkg");
                assert!(
                    !paths[0].starts_with(r"\\?\"),
                    "暂存路径不得带 Windows 逐字前缀，以免 CF_HDROP 粘贴异常"
                );
                let saved = PathBuf::from(&paths[0]).join("a.txt");
                assert_eq!(fs::read(&saved).expect("读回暂存文件"), b"0123456789");
                let _ = fs::remove_dir_all(&dl.staging_root);
            }
            other => panic!("期望 Completed，实际 {:?}", other),
        }
    }

    #[test]
    fn strip_windows_verbatim_prefix_handles_drive_and_unc_paths() {
        assert_eq!(
            strip_windows_verbatim_prefix(PathBuf::from(r"\\?\C:\Users\Administrator\Temp")),
            PathBuf::from(r"C:\Users\Administrator\Temp")
        );
        assert_eq!(
            strip_windows_verbatim_prefix(PathBuf::from(r"\\?\UNC\server\share\dir")),
            PathBuf::from(r"\\server\share\dir")
        );
        assert_eq!(
            strip_windows_verbatim_prefix(PathBuf::from(r"C:\plain\path")),
            PathBuf::from(r"C:\plain\path")
        );
        let base = staging_base_dir();
        assert!(!base.to_string_lossy().starts_with(r"\\?\"));
    }
}
