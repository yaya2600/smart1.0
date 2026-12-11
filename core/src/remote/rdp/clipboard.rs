//! 文本剪贴板（CLIPRDR）宿主侧后端。
//!
//! 为什么单独成文件：CLIPRDR 的回调后端是围绕协议状态机的一组 trait，
//! 和会话循环、帧分派是两套职责；塞进 `session.rs` 只会让那个文件更难读。
//!
//! 本版只做 `CF_UNICODETEXT` 双向：
//! - 远端 → 本地：`on_remote_copy` 只记 `want_paste`，真正发 `initiate_paste`
//!   由会话循环在安全点做；数据回来经 `on_format_data_response` 塞进通道。
//! - 本地 → 远端：界面写入 `pending_text`，会话循环取走后发 `initiate_copy`
//!   通告格式；远端来取时由 `on_format_data_request` 生成应答。
//! - `pending_text` 保留到下次 `set_local_text` 覆盖；请求路径只读不取走，
//!   远端重复拉取同一份文本时每次都能应答。
//!
//! 回调里拿不到 `&mut Cliprdr`，所有“要发包”的动作都只能先记在字段里，
//! 等会话循环统一 flush —— 这是本模块所有 `pending_*` 字段存在的原因。
//!
//! 文件剪贴板（`FileGroupDescriptorW` / `FileContents*`）本版不做：四个回调空实现，
//! 避免远端文件拖拽在半路把会话卡住。

use std::collections::VecDeque;
use std::fmt;

use ironrdp_cliprdr::backend::CliprdrBackend;
use ironrdp_cliprdr::pdu::{
    ClipboardFormat, ClipboardFormatId, ClipboardGeneralCapabilityFlags, FileContentsRequest,
    FileContentsResponse, FormatDataRequest, FormatDataResponse, LockDataId,
    OwnedFormatDataResponse,
};
use ironrdp_core::impl_as_any;
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use crate::remote::REMOTE_LOG_TARGET;

/// 远端 `FormatDataRequest` 待发应答队列上限：防止异常远端洪水请求耗尽内存，
/// 同时保留连续多次并发取数（例如多窗口监听剪贴板）而不覆盖前一条应答。
const MAX_PENDING_CLIPBOARD_RESPONSES: usize = 16;

/// 通告给远端的文本格式表：优先 Unicode（UTF-16LE），同时提供 ANSI `CF_TEXT` 兼容老旧应用。
///
/// 必须写成 `const` 数组：`ClipboardFormat::new` 是 `const fn`，而
/// `ClipboardFormatId::new` 不是；用关联常量才能落进常量数组。
pub(super) const TEXT_FORMATS: [ClipboardFormat; 2] = [
    ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT),
    ClipboardFormat::new(ClipboardFormatId::CF_TEXT),
];

/// 宿主侧剪贴板后端。
///
/// 安全与分层红线（L3 不碰桌面 GUI / 系统剪贴板）：本后端绝不主动读本机 OS 剪贴板，
/// 只应答由 L5 前端在用户显式粘贴时推送进来的 `pending_text`，避免远端主机在连接后
/// 静默发 `FormatDataRequest` 窃取操作员剪贴板，也不在会话线程里做阻塞 IPC。
pub(super) struct ClipboardBackend {
    /// 远端文本回流通道。`try_send` 失败说明前端已不关心，直接丢，不能阻塞会话线程。
    pub(super) remote_tx: mpsc::Sender<String>,
    /// 本地待通告文本。界面在用户显式粘贴时写入，由会话循环触发 `initiate_copy`。
    pub(super) pending_text: Option<String>,
    /// 已生成的应答 PDU 队列。回调里只能入队，发包交给会话循环按 FIFO 顺序写出，
    /// 避免连续多个 `FormatDataRequest` 覆盖掉前一条应答。
    pub(super) pending_responses: VecDeque<OwnedFormatDataResponse>,
    /// 远端剪贴板出现了文本、需要主动去取的格式（优先 `CF_UNICODETEXT`，回落 `CF_TEXT`）。
    pub(super) want_paste_format: Option<ClipboardFormatId>,
    /// 已发出的 `FormatDataRequest` 对应格式队列（FIFO），供回包解码区分 UTF-16LE 与 ANSI/GBK。
    pub(super) pending_paste_formats: VecDeque<ClipboardFormatId>,
    /// 服务端要求本地发一份格式表。
    ///
    /// 为什么单开一个标志：`MonitorReady` 阶段必须由客户端主动发
    /// `Capabilities + FormatList`，客户端状态机才会进 `Ready`；
    /// 回调里拿不到 `&mut Cliprdr`，只能记下来交给会话循环 flush。
    pub(super) want_format_list: bool,
    /// 当前 `pending_text` 是否已经通告给远端。
    ///
    /// 为什么要这个标志：`pending_text` 不能被 `initiate_copy` 取走——远端来取数据时
    /// 还要靠它生成应答。若只用 `pending_text.is_some()` 判断是否通告，会话循环每个
    /// 安全点（输入、读包、定时器）都会重发一次 FormatList，对端会反复收到同一份文本。
    /// 因此写入新文本时清位，成功发包后置位。
    pub(super) announced: bool,
    /// 是否已经打过剪贴板就绪的 INFO 日志（只打第一次）。
    ///
    /// 为什么单开一个标志：`on_ready` 回调和会话循环的定时 flush 都会看到 Ready，
    /// 两边都打会重复刷屏，只留第一条作为取证锚点。
    pub(super) ready_logged: bool,
    /// `CLIPRDR` 初始化时上报的临时目录。本版不做文件传输，但协议要求带这个 PDU。
    tmp: String,
}

impl ClipboardBackend {
    /// 建后端。`remote_tx` 是远端文本回前端的唯一出口。
    pub(super) fn new(remote_tx: mpsc::Sender<String>) -> Self {
        Self {
            remote_tx,
            pending_text: None,
            pending_responses: VecDeque::new(),
            want_paste_format: None,
            pending_paste_formats: VecDeque::new(),
            want_format_list: false,
            announced: false,
            ready_logged: false,
            tmp: std::env::temp_dir().to_string_lossy().into_owned(),
        }
    }

    /// 界面侧写入本地剪贴板文本。
    ///
    /// 只落字段、不发包：发包必须在会话线程的安全点做，否则会和
    /// `ActiveStage` 的写路径抢同一个 socket。
    pub(super) fn set_local_text(&mut self, text: String) {
        self.pending_text = Some(text);
        // 新内容必须重新通告一次，否则对端仍拿旧快照。
        self.announced = false;
    }

    /// 为一次 `FormatData` 请求准备应答文本（只使用界面显式推入的 `pending_text`）。
    fn build_local_text_response(&self, format: ClipboardFormatId) -> FormatDataResponse<'static> {
        match self.pending_text.as_deref().map(|raw| raw.trim_end_matches('\0')) {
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
            // 未推过文本或为空：必须回错误，不能空包，否则对端会一直等 dataLen。
            _ => {
                debug!(target: REMOTE_LOG_TARGET, "RDP 剪贴板无已推送文本可应答，回错误响应");
                FormatDataResponse::new_error()
            }
        }
    }
}

impl fmt::Debug for ClipboardBackend {
    /// 手写 `Debug`：文本内容可能是密码或私钥，日志里只打长度。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClipboardBackend")
            .field("pending_text_len", &self.pending_text.as_ref().map(String::len))
            .field("pending_responses_len", &self.pending_responses.len())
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
        // 本版不做文件剪贴板，也不做锁定协商，空能力位最稳。
        ClipboardGeneralCapabilityFlags::empty()
    }

    fn on_ready(&mut self) {
        info!(target: REMOTE_LOG_TARGET, "RDP 剪贴板通道已就绪");
    }

    fn on_request_format_list(&mut self) {
        // 初始化阶段服务端要一份本地格式表。这里不能发包（没有 `&mut Cliprdr`），
        // 只能置标志，由会话循环 flush 时发 `initiate_copy`。
        //
        // 这一步是必须的：客户端只有发出 FormatList、并收到对端
        // `FormatListResponse::Ok` 之后才进 Ready，否则后续
        // `initiate_paste` / `submit_format_data` 全部报错。
        self.want_format_list = true;
        info!(target: REMOTE_LOG_TARGET, "RDP 剪贴板请求本地格式表");
    }

    fn on_process_negotiated_capabilities(
        &mut self,
        capabilities: ClipboardGeneralCapabilityFlags,
    ) {
        info!(
            target: REMOTE_LOG_TARGET,
            ?capabilities,
            "RDP 剪贴板能力协商完成"
        );
    }

    fn on_remote_copy(&mut self, available_formats: &[ClipboardFormat]) {
        // 远端→本地唯一入口。只有远端剪贴板里真有文本才值得去拉，
        // 否则每次复制图片都会白跑一轮请求。
        // 远端每次复制都会走这里。无条件打一条 INFO：排查“远端复制了但本地没反应”时，
        // 第一个要回答的问题就是服务端到底有没有发 FormatList；没有这行只能靠猜。
        // 格式名可能为空（短格式名只有 id），所以用 Option 打印。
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
        let preferred = if available_formats
            .iter()
            .any(|format| format.id == ClipboardFormatId::CF_UNICODETEXT)
        {
            Some(ClipboardFormatId::CF_UNICODETEXT)
        } else if available_formats.iter().any(|format| format.id == ClipboardFormatId::CF_TEXT) {
            Some(ClipboardFormatId::CF_TEXT)
        } else {
            None
        };
        if let Some(format_id) = preferred {
            self.want_paste_format = Some(format_id);
            info!(
                target: REMOTE_LOG_TARGET,
                format_id = format_id.value(),
                "RDP 远端剪贴板含文本，等待拉取"
            );
        } else {
            debug!(target: REMOTE_LOG_TARGET, "RDP 远端剪贴板不含受支持的文本格式，忽略");
        }
    }

    fn on_format_data_request(&mut self, request: FormatDataRequest) {
        // 远端真的来取数据了，才谈得上“本地→远端可用”。这一条和
        // `on_format_data_response` 那条把两个方向各钉一个证据点。
        info!(
            target: REMOTE_LOG_TARGET,
            format_id = request.format.value(),
            has_local_text = self.pending_text.is_some(),
            "RDP 远端请求剪贴板数据"
        );
        // 只读不取：远端可能重复拉取（第二次粘贴 / 重发请求），同一份文本要能应答多次。
        let response = if request.format == ClipboardFormatId::CF_UNICODETEXT
            || request.format == ClipboardFormatId::CF_TEXT
        {
            self.build_local_text_response(request.format)
        } else {
            // 未通告的格式：本版只支持文本。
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
            // CF_TEXT 可能是 UTF-8 或中文 Windows 默认的 GBK：先尝试 UTF-8，失败退回 GBK。
            match std::str::from_utf8(slice) {
                Ok(text) => Ok(text.to_owned()),
                Err(_) => Ok(encoding_rs::GBK.decode(slice).0.into_owned()),
            }
        } else {
            response.to_unicode_string().map_err(|error| error.to_string())
        };
        match decoded {
            Ok(text) => {
                // 解码结果可能带尾 NUL，裁剪后再交给前端。
                let trimmed = text.trim_end_matches('\0');
                if trimmed.is_empty() {
                    debug!(target: REMOTE_LOG_TARGET, "RDP 剪贴板远端文本为空，忽略");
                    return;
                }
                match self.remote_tx.try_send(trimmed.to_owned()) {
                    // 远端→本地成功推给前端时打 INFO：这是“剪贴板真跑通”的唯一证据，
                    // 频率跟着用户复制动作走，不会刷屏。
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

    fn on_file_contents_request(&mut self, _request: FileContentsRequest) {
        // 文件剪贴板本版不做，收到请求只记日志；不回包，对端会按自身超时收尾。
        debug!(target: REMOTE_LOG_TARGET, "RDP 文件剪贴板请求已忽略（本版不支持文件传输）");
    }

    fn on_file_contents_response(&mut self, _response: FileContentsResponse<'_>) {
        debug!(target: REMOTE_LOG_TARGET, "RDP 文件剪贴板响应已忽略（本版不支持文件传输）");
    }

    fn on_lock(&mut self, _data_id: LockDataId) {
        // 不做文件剪贴板就不需要锁定语义；空实现避免误改状态。
    }

    fn on_unlock(&mut self, _data_id: LockDataId) {
        // 同上，锁定/解锁成对出现，都忽略。
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn backend() -> (ClipboardBackend, mpsc::Receiver<String>) {
        let (tx, rx) = mpsc::channel(4);
        (ClipboardBackend::new(tx), rx)
    }

    #[test]
    fn capabilities_stay_empty() {
        let (backend, _rx) = backend();
        assert!(backend.client_capabilities().is_empty());
    }

    #[test]
    fn remote_copy_marks_paste_only_for_text() {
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
    fn request_format_list_marks_flag() {
        let (mut backend, _rx) = backend();
        assert!(!backend.want_format_list);
        backend.on_request_format_list();
        assert!(backend.want_format_list);
    }

    #[test]
    fn format_data_request_without_text_returns_error() {
        let (mut backend, _rx) = backend();
        backend.on_format_data_request(FormatDataRequest {
            format: ClipboardFormatId::CF_UNICODETEXT,
        });
        let response = backend.pending_responses.pop_front().expect("应生成应答");
        assert!(response.is_error());
    }

    #[test]
    fn format_data_request_keeps_text_for_repeat() {
        let (mut backend, _rx) = backend();
        backend.set_local_text("hello".to_owned());
        // 远端可能对同一份文本连拉两次（第二次粘贴 / 重发请求），两次都必须应答成功。
        for _ in 0..2 {
            backend.on_format_data_request(FormatDataRequest {
                format: ClipboardFormatId::CF_UNICODETEXT,
            });
            let response = backend.pending_responses.pop_front().expect("应生成应答");
            assert!(!response.is_error());
            assert_eq!(response.to_unicode_string().unwrap(), "hello");
        }
        // 请求路径只读不取，文本留到下次 set_local_text 覆盖。
        assert_eq!(backend.pending_text.as_deref(), Some("hello"));
    }

    #[test]
    fn consecutive_format_data_requests_queue_without_overwriting() {
        let (mut backend, _rx) = backend();
        backend.set_local_text("queued".to_owned());
        backend.on_format_data_request(FormatDataRequest {
            format: ClipboardFormatId::CF_UNICODETEXT,
        });
        backend.on_format_data_request(FormatDataRequest { format: ClipboardFormatId::new(8) });
        assert_eq!(backend.pending_responses.len(), 2, "连续两条请求不得互相覆盖");
        let first = backend.pending_responses.pop_front().expect("首条应答");
        assert!(!first.is_error());
        assert_eq!(first.to_unicode_string().unwrap(), "queued");
        let second = backend.pending_responses.pop_front().expect("次条应答");
        assert!(second.is_error(), "未知格式应回错误应答");
    }

    #[test]
    fn format_data_request_ignores_trailing_nul_and_rejects_empty_text() {
        let (mut backend, _rx) = backend();
        backend.set_local_text("\0\0".to_owned());
        backend.on_format_data_request(FormatDataRequest {
            format: ClipboardFormatId::CF_UNICODETEXT,
        });
        let response = backend.pending_responses.pop_front().expect("应生成应答");
        assert!(response.is_error(), "仅含 NUL 的文本必须按空文本回错");

        backend.set_local_text("safe-paste\0".to_owned());
        backend.on_format_data_request(FormatDataRequest {
            format: ClipboardFormatId::CF_UNICODETEXT,
        });
        let response = backend.pending_responses.pop_front().expect("应生成应答");
        assert!(!response.is_error());
        assert_eq!(response.to_unicode_string().unwrap(), "safe-paste");
    }

    #[test]
    fn format_data_response_pushes_text_into_channel() {
        let (mut backend, mut rx) = backend();
        backend.on_format_data_response(FormatDataResponse::new_unicode_string("hi"));
        let text = rx.try_recv().expect("应收到文本");
        assert_eq!(text, "hi");
    }
}
