//! 文本与文件剪贴板（CLIPRDR）宿主侧后端。
//!
//! 为什么单独成文件：CLIPRDR 的回调后端是围绕协议状态机的一组 trait，
//! 和会话循环、帧分派是两套职责；塞进 `session.rs` 只会让那个文件更难读。
//!
//! 本模块支持双向文本（`CF_UNICODETEXT` / `CF_TEXT`）与双向文件
//! （`FileGroupDescriptorW` + `FileContentsRequest/Response` + 锁快照）：
//! - 远端 → 本地：
//!   - 文本：`on_remote_copy` 选中文本格式，`on_format_data_response` 经 `remote_tx` 回流；
//!   - 文件：`on_remote_copy` 优先选中 `FileGroupDescriptorW`，`on_remote_file_list` 启动
//!     分块下载到 `%TEMP%\SmartLink-rdp-clip\`，整批落盘后把顶层路径经 `remote_tx` 回流给本机 `CF_HDROP`。
//! - 本地 → 远端：
//!   - 文本：界面推入 `set_local_text`，会话循环发 `initiate_copy`，远端拉取时应答；
//!   - 文件：界面推入 `set_local_files`，扫描目录树后会话循环发 `initiate_file_copy`，
//!     远端发 `FileContentsRequest(SIZE/RANGE)` 时按锁快照或当前列表分块读盘应答。
//!
//! 回调里拿不到 `&mut Cliprdr`，所有“要发包”的动作都只能先记在字段里，
//! 等会话循环统一 flush —— 这是本模块所有 `pending_*` 字段存在的原因。

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::Arc;

use ironrdp_cliprdr::backend::CliprdrBackend;
use ironrdp_cliprdr::pdu::{
    ClipboardFormat, ClipboardFormatId, ClipboardFormatName, ClipboardGeneralCapabilityFlags,
    FileContentsRequest, FileContentsResponse, FileDescriptor, FormatDataRequest,
    FormatDataResponse, LockDataId, OwnedFormatDataResponse,
};
use ironrdp_core::impl_as_any;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use super::clipboard_files::{
    DownloadStep, LocalClipFile, RemoteFileDownload, build_local_file_entries,
    cleanup_stale_staging_dirs, serve_file_contents_request,
};
use crate::remote::REMOTE_LOG_TARGET;

/// 远端 `FormatDataRequest` 待发应答队列上限：防止异常远端洪水请求耗尽内存。
const MAX_PENDING_CLIPBOARD_RESPONSES: usize = 16;
/// 远端 `FileContentsRequest` 待发应答队列上限：允许并发/流水线拉块而不撑爆内存。
const MAX_PENDING_FILE_RESPONSES: usize = 64;
/// 本地已锁定文件列表快照数量上限，防止远端无限发 `LockData` 耗尽内存。
const MAX_LOCKED_FILE_SNAPSHOTS: usize = 32;

/// 通告给远端的文本格式表：优先 Unicode（UTF-16LE），同时提供 ANSI `CF_TEXT` 兼容老旧应用。
pub(super) const TEXT_FORMATS: [ClipboardFormat; 2] = [
    ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT),
    ClipboardFormat::new(ClipboardFormatId::CF_TEXT),
];

/// 远端剪贴板回流给 L5 前端的载荷：纯文本或已暂存落盘的本地顶层文件路径列表。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum RdpClipboardPayload {
    /// 纯文本内容（UTF-8）。
    Text {
        /// 远端复制的文本原文。
        text: String,
    },
    /// 远端复制并已完成暂存落盘的文件/目录绝对路径列表，供本机写入 `CF_HDROP`。
    Files {
        /// 暂存目录内的顶层文件/目录绝对路径。
        paths: Vec<String>,
    },
}

/// 本地待通告给远端的剪贴板内容（文本与文件互斥，与操作系统剪贴板语义一致）。
#[derive(Debug, Clone)]
pub(super) enum LocalClipboardContent {
    /// 纯文本。
    Text(String),
    /// 已扫描好的本地文件/目录条目列表。
    Files(Arc<Vec<LocalClipFile>>),
}

/// 宿主侧剪贴板后端。
///
/// 安全与分层红线（L3 不碰桌面 GUI / 系统剪贴板）：本后端绝不主动读本机 OS 剪贴板，
/// 只应答由 L5 前端在用户聚焦/粘贴时推入的文本或文件路径列表。
pub(super) struct ClipboardBackend {
    /// 所属 RDP 会话标识，用于隔离远端文件暂存目录。
    session_id: u64,
    /// 远端文本/文件回流通道。`try_send` 失败说明前端已不关心，直接丢，不能阻塞会话线程。
    pub(super) remote_tx: mpsc::Sender<RdpClipboardPayload>,
    /// 服务端与本端交集后的能力位，用于判定远端是否允许文件流传输。
    pub(super) negotiated_capabilities: ClipboardGeneralCapabilityFlags,
    /// 本地待通告内容（文本或文件列表）。
    pub(super) pending_local: Option<LocalClipboardContent>,
    /// 按远端 `LockDataId` 锁定的本地文件列表快照，保障传输中途本地剪贴板变更不中断上传。
    locked_local_files: HashMap<u32, Arc<Vec<LocalClipFile>>>,
    /// 已生成的 `FormatDataResponse` 队列（文本等格式）。
    pub(super) pending_responses: VecDeque<OwnedFormatDataResponse>,
    /// 已生成的 `FileContentsResponse` 队列（本地 → 远端文件分块应答）。
    pub(super) pending_file_responses: VecDeque<FileContentsResponse<'static>>,
    /// 待发出的 `FileContentsRequest` 队列（远端 → 本地文件拉取请求）。
    pub(super) pending_file_requests: VecDeque<FileContentsRequest>,
    /// 远端剪贴板出现了文本或文件列表、需要主动去取的格式 ID。
    pub(super) want_paste_format: Option<ClipboardFormatId>,
    /// 已发出的文本 `FormatDataRequest` 对应格式队列（FIFO），供回包解码区分 UTF-16LE 与 ANSI/GBK。
    pub(super) pending_paste_formats: VecDeque<ClipboardFormatId>,
    /// 服务端要求本地发一份格式表（`MonitorReady` 初始化握手阶段）。
    pub(super) want_format_list: bool,
    /// 当前 `pending_local` 是否已经通告给远端。
    pub(super) announced: bool,
    /// 是否已经打过剪贴板就绪的 INFO 日志（只打第一次）。
    pub(super) ready_logged: bool,
    /// 正在进行的远端 → 本地文件下载状态机。
    active_download: Option<RemoteFileDownload>,
    /// 远端文件下载批次递增序号。
    download_batch_seq: u64,
    /// 远端文件拉取 `stream_id` 递增计数器。
    next_stream_id: u32,
    /// `CLIPRDR` 初始化时上报的临时目录。
    tmp: String,
}

impl ClipboardBackend {
    /// 建后端并顺手清理超过保留期的历史暂存目录。
    pub(super) fn new(session_id: u64, remote_tx: mpsc::Sender<RdpClipboardPayload>) -> Self {
        cleanup_stale_staging_dirs();
        Self {
            session_id,
            remote_tx,
            negotiated_capabilities: ClipboardGeneralCapabilityFlags::empty(),
            pending_local: None,
            locked_local_files: HashMap::new(),
            pending_responses: VecDeque::new(),
            pending_file_responses: VecDeque::new(),
            pending_file_requests: VecDeque::new(),
            want_paste_format: None,
            pending_paste_formats: VecDeque::new(),
            want_format_list: false,
            announced: false,
            ready_logged: false,
            active_download: None,
            download_batch_seq: 0,
            next_stream_id: 0,
            tmp: std::env::temp_dir().to_string_lossy().into_owned(),
        }
    }

    /// 界面侧写入本地剪贴板文本。
    pub(super) fn set_local_text(&mut self, text: String) {
        self.pending_local = Some(LocalClipboardContent::Text(text));
        self.announced = false;
    }

    /// 界面侧写入本地剪贴板文件路径列表（从 Windows `CF_HDROP` 读取）。
    pub(super) fn set_local_files(&mut self, paths: Vec<String>) {
        let entries = build_local_file_entries(&paths);
        if entries.is_empty() {
            warn!(
                target: REMOTE_LOG_TARGET,
                requested = paths.len(),
                "RDP 本地剪贴板文件路径扫描结果为空，未通告文件列表"
            );
            return;
        }
        info!(
            target: REMOTE_LOG_TARGET,
            roots = paths.len(),
            entries = entries.len(),
            "RDP 本地剪贴板文件扫描完成，等待向远端通告"
        );
        self.pending_local = Some(LocalClipboardContent::Files(Arc::new(entries)));
        self.announced = false;
    }

    /// 返回当前待通告本地文件的 `FileDescriptor` 列表（仅当待通告项为文件时返回 `Some`）。
    pub(super) fn pending_file_descriptors(&self) -> Option<Vec<FileDescriptor>> {
        match self.pending_local.as_ref() {
            Some(LocalClipboardContent::Files(entries)) => {
                Some(entries.iter().map(|entry| entry.descriptor.clone()).collect())
            }
            _ => None,
        }
    }

    /// 返回当前待通告本地文本的字符数（仅当待通告项为文本时返回 `Some`）。
    pub(super) fn pending_text_chars(&self) -> Option<usize> {
        match self.pending_local.as_ref() {
            Some(LocalClipboardContent::Text(text)) => Some(text.chars().count()),
            _ => None,
        }
    }

    /// 是否支持文件流剪贴板（由客户端与服务端能力交集决定）。
    pub(super) fn supports_file_clipboard(&self) -> bool {
        self.negotiated_capabilities
            .contains(ClipboardGeneralCapabilityFlags::STREAM_FILECLIP_ENABLED)
    }

    /// 为一次文本 `FormatDataRequest` 生成应答。
    fn build_local_text_response(&self, format: ClipboardFormatId) -> FormatDataResponse<'static> {
        let local_text = match self.pending_local.as_ref() {
            Some(LocalClipboardContent::Text(text)) => Some(text.trim_end_matches('\0')),
            _ => None,
        };
        match local_text {
            Some(text) if !text.is_empty() => {
                debug!(
                    target: REMOTE_LOG_TARGET,
                    bytes = text.len(),
                    format_id = format.value(),
                    "RDP 剪贴板使用已推送文本应答远端取数"
                );
                if format == ClipboardFormatId::CF_TEXT {
                    FormatDataResponse::new_string(text)
                } else {
                    FormatDataResponse::new_unicode_string(text)
                }
            }
            _ => {
                debug!(target: REMOTE_LOG_TARGET, "RDP 剪贴板无已推送文本可应答，回错误响应");
                FormatDataResponse::new_error()
            }
        }
    }

    /// 处理远端文件下载推进结果：要么排入下一条拉取请求，要么把落盘路径推给前端。
    fn apply_download_step(&mut self, step: DownloadStep) {
        match step {
            DownloadStep::SendRequest(req) => {
                self.pending_file_requests.push_back(req);
            }
            DownloadStep::Completed { paths, total_bytes } => {
                self.active_download = None;
                let count = paths.len();
                match self.remote_tx.try_send(RdpClipboardPayload::Files { paths }) {
                    Ok(()) => info!(
                        target: REMOTE_LOG_TARGET,
                        count,
                        total_bytes,
                        "RDP 剪贴板已把远端暂存文件推给前端写入本机剪贴板"
                    ),
                    Err(mpsc::error::TrySendError::Full(_)) => warn!(
                        target: REMOTE_LOG_TARGET,
                        count,
                        "RDP 剪贴板前端通道已满，丢弃远端文件列表通知"
                    ),
                    Err(mpsc::error::TrySendError::Closed(_)) => debug!(
                        target: REMOTE_LOG_TARGET,
                        "RDP 剪贴板前端通道已关闭，丢弃远端文件列表通知"
                    ),
                }
            }
            DownloadStep::Failed => {
                self.active_download = None;
                warn!(target: REMOTE_LOG_TARGET, "RDP 远端剪贴板文件暂存未产出可用文件");
            }
        }
    }
}

impl fmt::Debug for ClipboardBackend {
    /// 手写 `Debug`：文本内容可能是密码或私钥，日志里只打摘要长度。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let local_summary = match self.pending_local.as_ref() {
            Some(LocalClipboardContent::Text(t)) => format!("Text({} bytes)", t.len()),
            Some(LocalClipboardContent::Files(v)) => format!("Files({} entries)", v.len()),
            None => "None".to_owned(),
        };
        f.debug_struct("ClipboardBackend")
            .field("session_id", &self.session_id)
            .field("pending_local", &local_summary)
            .field("locked_snapshots", &self.locked_local_files.len())
            .field("pending_responses_len", &self.pending_responses.len())
            .field("pending_file_responses_len", &self.pending_file_responses.len())
            .field("pending_file_requests_len", &self.pending_file_requests.len())
            .field("want_paste_format", &self.want_paste_format)
            .field("want_format_list", &self.want_format_list)
            .field("announced", &self.announced)
            .finish()
    }
}

impl_as_any!(ClipboardBackend);

impl CliprdrBackend for ClipboardBackend {
    fn temporary_directory(&self) -> &str {
        &self.tmp
    }

    fn client_capabilities(&self) -> ClipboardGeneralCapabilityFlags {
        // 声明长格式名、流式文件剪贴板、隐藏源路径、锁定快照与 >4GiB 大文件偏移支持。
        ClipboardGeneralCapabilityFlags::USE_LONG_FORMAT_NAMES
            | ClipboardGeneralCapabilityFlags::STREAM_FILECLIP_ENABLED
            | ClipboardGeneralCapabilityFlags::FILECLIP_NO_FILE_PATHS
            | ClipboardGeneralCapabilityFlags::CAN_LOCK_CLIPDATA
            | ClipboardGeneralCapabilityFlags::HUGE_FILE_SUPPORT_ENABLED
    }

    fn on_ready(&mut self) {
        info!(target: REMOTE_LOG_TARGET, "RDP 剪贴板通道已就绪");
    }

    fn on_request_format_list(&mut self) {
        self.want_format_list = true;
        info!(target: REMOTE_LOG_TARGET, "RDP 剪贴板请求本地格式表");
    }

    fn on_process_negotiated_capabilities(
        &mut self,
        capabilities: ClipboardGeneralCapabilityFlags,
    ) {
        self.negotiated_capabilities = capabilities;
        info!(
            target: REMOTE_LOG_TARGET,
            ?capabilities,
            file_clip_enabled = capabilities
                .contains(ClipboardGeneralCapabilityFlags::STREAM_FILECLIP_ENABLED),
            "RDP 剪贴板能力协商完成"
        );
    }

    fn on_remote_copy(&mut self, available_formats: &[ClipboardFormat]) {
        let format_summary: Vec<String> = available_formats
            .iter()
            .map(|format| match format.name.as_ref() {
                Some(name) => format!("{}:{}", format.id.value(), name.value()),
                None => format.id.value().to_string(),
            })
            .collect();
        info!(
            target: REMOTE_LOG_TARGET,
            format_count = available_formats.len(),
            formats = ?format_summary,
            "RDP 收到远端剪贴板格式表"
        );

        // 文件列表优先于纯文本：Windows 资源管理器复制文件时会同时带 FileGroupDescriptorW，
        // 只有优先拉取它才能把真实文件同步到本机剪贴板。
        let file_list_id = if self.supports_file_clipboard() {
            available_formats
                .iter()
                .find(|format| {
                    format.name.as_ref().is_some_and(|name| {
                        name.value().eq_ignore_ascii_case(ClipboardFormatName::FILE_LIST.value())
                    })
                })
                .map(|format| format.id)
        } else {
            None
        };

        if let Some(format_id) = file_list_id {
            self.want_paste_format = Some(format_id);
            info!(
                target: REMOTE_LOG_TARGET,
                format_id = format_id.value(),
                "RDP 远端剪贴板含文件列表（FileGroupDescriptorW），等待拉取"
            );
            return;
        }

        let preferred_text = if available_formats
            .iter()
            .any(|format| format.id == ClipboardFormatId::CF_UNICODETEXT)
        {
            Some(ClipboardFormatId::CF_UNICODETEXT)
        } else if available_formats.iter().any(|format| format.id == ClipboardFormatId::CF_TEXT) {
            Some(ClipboardFormatId::CF_TEXT)
        } else {
            None
        };
        if let Some(format_id) = preferred_text {
            self.want_paste_format = Some(format_id);
            info!(
                target: REMOTE_LOG_TARGET,
                format_id = format_id.value(),
                "RDP 远端剪贴板含文本，等待拉取"
            );
        } else {
            debug!(target: REMOTE_LOG_TARGET, "RDP 远端剪贴板不含受支持的文本或文件格式，忽略");
        }
    }

    fn on_format_data_request(&mut self, request: FormatDataRequest) {
        let has_local_text = matches!(self.pending_local, Some(LocalClipboardContent::Text(_)));
        info!(
            target: REMOTE_LOG_TARGET,
            format_id = request.format.value(),
            has_local_text,
            "RDP 远端请求剪贴板数据"
        );
        let response = if request.format == ClipboardFormatId::CF_UNICODETEXT
            || request.format == ClipboardFormatId::CF_TEXT
        {
            self.build_local_text_response(request.format)
        } else {
            FormatDataResponse::new_error()
        };
        if self.pending_responses.len() >= MAX_PENDING_CLIPBOARD_RESPONSES {
            self.pending_responses.pop_front();
            warn!(
                target: REMOTE_LOG_TARGET,
                limit = MAX_PENDING_CLIPBOARD_RESPONSES,
                "RDP 剪贴板待发应答队列已满，丢弃最早一条应答"
            );
        }
        self.pending_responses.push_back(response);
    }

    fn on_format_data_response(&mut self, response: FormatDataResponse<'_>) {
        let requested_format =
            self.pending_paste_formats.pop_front().unwrap_or(ClipboardFormatId::CF_UNICODETEXT);
        info!(
            target: REMOTE_LOG_TARGET,
            is_error = response.is_error(),
            format_id = requested_format.value(),
            "RDP 收到远端剪贴板数据响应"
        );
        if response.is_error() {
            debug!(target: REMOTE_LOG_TARGET, "RDP 剪贴板远端返回错误响应");
            return;
        }
        let decoded = if requested_format == ClipboardFormatId::CF_TEXT {
            let raw = response.data();
            let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
            let slice = &raw[..end];
            match std::str::from_utf8(slice) {
                Ok(text) => Ok(text.to_owned()),
                Err(_) => Ok(encoding_rs::GBK.decode(slice).0.into_owned()),
            }
        } else {
            response.to_unicode_string().map_err(|error| error.to_string())
        };
        match decoded {
            Ok(text) => {
                let trimmed = text.trim_end_matches('\0');
                if trimmed.is_empty() {
                    debug!(target: REMOTE_LOG_TARGET, "RDP 剪贴板远端文本为空，忽略");
                    return;
                }
                match self
                    .remote_tx
                    .try_send(RdpClipboardPayload::Text { text: trimmed.to_owned() })
                {
                    Ok(()) => info!(
                        target: REMOTE_LOG_TARGET,
                        chars = trimmed.chars().count(),
                        "RDP 剪贴板已把远端文本推给前端"
                    ),
                    Err(mpsc::error::TrySendError::Full(_)) => warn!(
                        target: REMOTE_LOG_TARGET,
                        "RDP 剪贴板前端通道已满，丢弃远端文本"
                    ),
                    Err(mpsc::error::TrySendError::Closed(_)) => debug!(
                        target: REMOTE_LOG_TARGET,
                        "RDP 剪贴板前端通道已关闭，丢弃远端文本"
                    ),
                }
            }
            Err(error) => debug!(
                target: REMOTE_LOG_TARGET,
                %error,
                "RDP 剪贴板远端文本解码失败"
            ),
        }
    }

    fn on_remote_file_list(&mut self, files: &[FileDescriptor], clip_data_id: Option<u32>) {
        // 新的远端文件列表到达：若之前还有未完成的下载，先取消并清理半成品。
        if let Some(prev) = self.active_download.take() {
            prev.cancel();
        }
        self.pending_file_requests.clear();
        // `initiate_paste(FileGroupDescriptorW)` 曾往 `pending_paste_formats` 压过一次占位，
        // 上游把该响应分流到了 `on_remote_file_list` 而不会调 `on_format_data_response`，此处同步弹出。
        let _ = self.pending_paste_formats.pop_front();

        info!(
            target: REMOTE_LOG_TARGET,
            file_count = files.len(),
            clip_data_id = ?clip_data_id,
            "RDP 收到远端剪贴板文件列表，开始暂存下载"
        );
        if files.is_empty() {
            return;
        }
        self.download_batch_seq = self.download_batch_seq.saturating_add(1);
        match RemoteFileDownload::start(
            self.session_id,
            self.download_batch_seq,
            files,
            clip_data_id,
            &mut self.next_stream_id,
        ) {
            Ok((download, step)) => {
                self.active_download = Some(download);
                self.apply_download_step(step);
            }
            Err(error) => {
                warn!(target: REMOTE_LOG_TARGET, %error, "RDP 启动远端剪贴板文件暂存失败");
            }
        }
    }

    fn on_file_contents_request(&mut self, request: FileContentsRequest) {
        let entries =
            request.data_id.and_then(|id| self.locked_local_files.get(&id)).cloned().or_else(
                || match self.pending_local.as_ref() {
                    Some(LocalClipboardContent::Files(list)) => Some(Arc::clone(list)),
                    _ => None,
                },
            );
        let response = match entries.as_deref() {
            Some(list) => serve_file_contents_request(list, &request),
            None => FileContentsResponse::new_error(request.stream_id),
        };
        debug!(
            target: REMOTE_LOG_TARGET,
            stream_id = request.stream_id,
            index = request.index,
            flags = ?request.flags,
            position = request.position,
            requested = request.requested_size,
            is_error = response.is_error(),
            sent_bytes = response.data().len(),
            "RDP 应答远端文件内容请求"
        );
        if self.pending_file_responses.len() >= MAX_PENDING_FILE_RESPONSES {
            self.pending_file_responses.pop_front();
            warn!(
                target: REMOTE_LOG_TARGET,
                limit = MAX_PENDING_FILE_RESPONSES,
                "RDP 文件剪贴板应答队列已满，丢弃最早一条"
            );
        }
        self.pending_file_responses.push_back(response);
    }

    fn on_file_contents_response(&mut self, response: FileContentsResponse<'_>) {
        let Some(mut download) = self.active_download.take() else {
            debug!(
                target: REMOTE_LOG_TARGET,
                stream_id = response.stream_id(),
                "RDP 收到无在途下载的文件内容响应，忽略"
            );
            return;
        };
        let step = download.on_response(&response, &mut self.next_stream_id);
        self.active_download = Some(download);
        if let Some(step) = step {
            self.apply_download_step(step);
        }
    }

    fn on_lock(&mut self, data_id: LockDataId) {
        if self.locked_local_files.len() >= MAX_LOCKED_FILE_SNAPSHOTS {
            warn!(
                target: REMOTE_LOG_TARGET,
                clip_data_id = data_id.0,
                "RDP 本地文件剪贴板锁定快照数已达上限，忽略新锁"
            );
            return;
        }
        if let Some(LocalClipboardContent::Files(entries)) = self.pending_local.as_ref() {
            self.locked_local_files.insert(data_id.0, Arc::clone(entries));
            debug!(
                target: REMOTE_LOG_TARGET,
                clip_data_id = data_id.0,
                entries = entries.len(),
                "RDP 已锁定本地剪贴板文件快照"
            );
        }
    }

    fn on_unlock(&mut self, data_id: LockDataId) {
        if self.locked_local_files.remove(&data_id.0).is_some() {
            debug!(
                target: REMOTE_LOG_TARGET,
                clip_data_id = data_id.0,
                "RDP 已释放本地剪贴板文件快照锁"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use ironrdp_cliprdr::pdu::FileContentsFlags;

    use super::*;

    fn backend() -> (ClipboardBackend, mpsc::Receiver<RdpClipboardPayload>) {
        let (tx, rx) = mpsc::channel(4);
        (ClipboardBackend::new(1, tx), rx)
    }

    #[test]
    fn capabilities_advertise_file_clipboard_and_locking() {
        let (backend, _rx) = backend();
        let caps = backend.client_capabilities();
        assert!(caps.contains(ClipboardGeneralCapabilityFlags::USE_LONG_FORMAT_NAMES));
        assert!(caps.contains(ClipboardGeneralCapabilityFlags::STREAM_FILECLIP_ENABLED));
        assert!(caps.contains(ClipboardGeneralCapabilityFlags::FILECLIP_NO_FILE_PATHS));
        assert!(caps.contains(ClipboardGeneralCapabilityFlags::CAN_LOCK_CLIPDATA));
        assert!(caps.contains(ClipboardGeneralCapabilityFlags::HUGE_FILE_SUPPORT_ENABLED));
    }

    #[test]
    fn remote_copy_prefers_file_list_over_text_when_file_clip_negotiated() {
        let (mut backend, _rx) = backend();
        backend.on_process_negotiated_capabilities(
            ClipboardGeneralCapabilityFlags::USE_LONG_FORMAT_NAMES
                | ClipboardGeneralCapabilityFlags::STREAM_FILECLIP_ENABLED,
        );
        let file_id = ClipboardFormatId::new(0xC0FE);
        backend.on_remote_copy(&[
            ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT),
            ClipboardFormat::new(file_id).with_name(ClipboardFormatName::FILE_LIST),
        ]);
        assert_eq!(backend.want_paste_format, Some(file_id));
    }

    #[test]
    fn remote_copy_falls_back_to_text_without_file_list() {
        let (mut backend, _rx) = backend();
        backend.on_remote_copy(&[ClipboardFormat::new(ClipboardFormatId::new(8))]);
        assert!(backend.want_paste_format.is_none());

        backend.on_remote_copy(&[ClipboardFormat::new(ClipboardFormatId::CF_TEXT)]);
        assert_eq!(backend.want_paste_format, Some(ClipboardFormatId::CF_TEXT));

        backend.on_remote_copy(&[
            ClipboardFormat::new(ClipboardFormatId::CF_TEXT),
            ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT),
        ]);
        assert_eq!(backend.want_paste_format, Some(ClipboardFormatId::CF_UNICODETEXT));
    }

    #[test]
    fn format_data_request_keeps_text_for_repeat() {
        let (mut backend, _rx) = backend();
        backend.set_local_text("hello".to_owned());
        for _ in 0..2 {
            backend.on_format_data_request(FormatDataRequest {
                format: ClipboardFormatId::CF_UNICODETEXT,
            });
            let response = backend.pending_responses.pop_front().expect("应生成应答");
            assert!(!response.is_error());
            assert_eq!(response.to_unicode_string().unwrap(), "hello");
        }
        assert_eq!(backend.pending_text_chars(), Some(5));
    }

    #[test]
    fn format_data_response_pushes_text_payload_into_channel() {
        let (mut backend, mut rx) = backend();
        backend.on_format_data_response(FormatDataResponse::new_unicode_string("hi"));
        let payload = rx.try_recv().expect("应收到文本载荷");
        assert_eq!(payload, RdpClipboardPayload::Text { text: "hi".to_owned() });
    }

    #[test]
    fn lock_snapshot_continues_serving_files_after_local_clipboard_changes() {
        let dir = tempfile::tempdir().expect("创建临时目录");
        let file = dir.path().join("sample.txt");
        std::fs::write(&file, b"payload-data").expect("写入测试文件");

        let (mut backend, _rx) = backend();
        backend.set_local_files(vec![file.to_string_lossy().into_owned()]);
        backend.on_lock(LockDataId(42));
        // 本地剪贴板被新文本覆盖后，带 clip_data_id=42 的请求仍必须能读到锁定快照。
        backend.set_local_text("new text".to_owned());

        backend.on_file_contents_request(FileContentsRequest {
            stream_id: 9,
            index: 0,
            flags: FileContentsFlags::RANGE,
            position: 0,
            requested_size: 12,
            data_id: Some(42),
        });
        let resp = backend.pending_file_responses.pop_front().expect("应生成文件内容应答");
        assert!(!resp.is_error());
        assert_eq!(resp.data(), b"payload-data");

        backend.on_unlock(LockDataId(42));
        backend.on_file_contents_request(FileContentsRequest {
            stream_id: 10,
            index: 0,
            flags: FileContentsFlags::RANGE,
            position: 0,
            requested_size: 12,
            data_id: Some(42),
        });
        let after_unlock = backend.pending_file_responses.pop_front().expect("应生成错误应答");
        assert!(after_unlock.is_error(), "解锁后不应再提供已覆盖的旧文件");
    }
}
