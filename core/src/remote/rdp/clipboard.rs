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

use std::fmt;
use std::thread::sleep;
use std::time::Duration;

use ironrdp_cliprdr::backend::CliprdrBackend;
use ironrdp_cliprdr::pdu::{
    ClipboardFormat, ClipboardFormatId, ClipboardGeneralCapabilityFlags, FileContentsRequest,
    FileContentsResponse, FormatDataRequest, FormatDataResponse, LockDataId,
    OwnedFormatDataResponse,
};
use ironrdp_core::impl_as_any;
use tokio::sync::mpsc;
use tracing::{debug, info};

use crate::remote::REMOTE_LOG_TARGET;

/// 只通告 Unicode 文本一种格式。
///
/// 必须写成 `const` 数组：`ClipboardFormat::new` 是 `const fn`，而
/// `ClipboardFormatId::new` 不是；用关联常量才能落进常量数组。
pub(super) const TEXT_FORMATS: [ClipboardFormat; 1] =
    [ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT)];

/// 打开系统剪贴板的有限重试次数。
///
/// 与 Tauri 命令层（`master/src-tauri/src/commands/system_clipboard.rs`）同一策略：
/// Windows 上别的进程（输入法、截图工具）会短暂独占剪贴板，`OpenClipboard`
/// 返回 `ERROR_ACCESS_DENIED` 是常态，重试几次就能拿到。
const CLIPBOARD_RETRY_ATTEMPTS: u32 = 3;

/// 每次重试前的等待时间（毫秒）。
const CLIPBOARD_RETRY_DELAY_MS: u64 = 30;

/// 同步读取本机系统剪贴板的纯文本；没有文本或彻底读不到都返回 `None`。
///
/// 为什么允许在协议回调里同步阻塞：`on_format_data_request` 必须在本回调内生成
/// 应答（异步转一圈回来时服务端早已超时），而最坏 3×30 ms 的等待只在用户按粘贴的
/// 瞬间发生。`ContentNotAvailable`（剪贴板里只有图片）按“无文本”处理，不算错误。
fn read_system_text_blocking() -> Option<String> {
    let mut last_error: Option<String> = None;
    for attempt in 0..CLIPBOARD_RETRY_ATTEMPTS {
        match arboard::Clipboard::new() {
            Ok(mut clipboard) => match clipboard.get_text() {
                Ok(text) => return Some(text),
                Err(arboard::Error::ContentNotAvailable) => return None,
                Err(error) => last_error = Some(error.to_string()),
            },
            Err(error) => last_error = Some(error.to_string()),
        }
        if attempt + 1 < CLIPBOARD_RETRY_ATTEMPTS {
            sleep(Duration::from_millis(CLIPBOARD_RETRY_DELAY_MS));
        }
    }
    debug!(
        target: REMOTE_LOG_TARGET,
        error = ?last_error,
        "RDP 读系统剪贴板失败"
    );
    None
}

/// 宿主侧剪贴板后端。
pub(super) struct ClipboardBackend {
    /// 远端文本回流通道。`try_send` 失败说明前端已不关心，直接丢，不能阻塞会话线程。
    pub(super) remote_tx: mpsc::Sender<String>,
    /// 本地待通告文本。界面写入后由会话循环取走并触发 `initiate_copy`。
    pub(super) pending_text: Option<String>,
    /// 已生成的应答 PDU。回调里只能写字段，发包交给会话循环。
    pub(super) pending_response: Option<OwnedFormatDataResponse>,
    /// 远端剪贴板出现了文本、需要主动去取。
    pub(super) want_paste: bool,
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
    /// 读取系统剪贴板的注入点。
    ///
    /// 生产环境固定指向 `read_system_text_blocking`；单测必须换成固定返回值，
    /// 否则用例会读到开发机剪贴板里恰好存在的文本，结果不可复现。
    system_text: fn() -> Option<String>,
    /// `CLIPRDR` 初始化时上报的临时目录。本版不做文件传输，但协议要求带这个 PDU。
    tmp: String,
}

impl ClipboardBackend {
    /// 建后端。`remote_tx` 是远端文本回前端的唯一出口。
    pub(super) fn new(remote_tx: mpsc::Sender<String>) -> Self {
        Self {
            remote_tx,
            pending_text: None,
            pending_response: None,
            want_paste: false,
            want_format_list: false,
            announced: false,
            ready_logged: false,
            system_text: read_system_text_blocking,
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

    /// 为一次 `FormatData` 请求准备应答文本。
    ///
    /// 为什么优先读系统剪贴板而不是直接用 `pending_text`：界面只会在“本地按
    /// Ctrl+V”时推一次文本，之后用户若在别的程序里复制了新内容，`pending_text`
    /// 就是过期快照，远端再按 Ctrl+V 会粘到旧文本。系统剪贴板才是“此刻真正
    /// 想粘贴的内容”；读不到（被占用 / 只有图片）时才退回缓存兜底。
    fn resolve_local_text(&mut self) -> FormatDataResponse<'static> {
        if let Some(raw) = (self.system_text)() {
            let text = raw.trim_end_matches('\0').to_owned();
            if !text.is_empty() {
                info!(
                    target: REMOTE_LOG_TARGET,
                    bytes = text.len(),
                    "RDP 剪贴板按需读取本地文本"
                );
                // 同步进缓存：紧随其后的重复拉取不必再开系统剪贴板。
                // 格式表在 Ready 阶段已通告过，这里不再触发新的 announce。
                self.pending_text = Some(text.clone());
                self.announced = true;
                return FormatDataResponse::new_unicode_string(&text);
            }
        }
        match self.pending_text.clone() {
            // 系统剪贴板无文本时用最近一次推送的内容兜底：那条确定是用户想发给远端的。
            Some(text) => {
                debug!(
                    target: REMOTE_LOG_TARGET,
                    bytes = text.len(),
                    "RDP 系统剪贴板无文本，改用最近推送缓存应答"
                );
                FormatDataResponse::new_unicode_string(&text)
            }
            // 两个来源都为空：必须回错误，不能空包，否则对端会一直等 dataLen。
            None => {
                info!(target: REMOTE_LOG_TARGET, "RDP 剪贴板无文本可应答，回错误响应");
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
            .field("has_response", &self.pending_response.is_some())
            .field("want_paste", &self.want_paste)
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
        let has_text =
            available_formats.iter().any(|format| format.id == ClipboardFormatId::CF_UNICODETEXT);
        if has_text {
            self.want_paste = true;
            info!(target: REMOTE_LOG_TARGET, "RDP 远端剪贴板含文本，等待拉取");
        } else {
            debug!(target: REMOTE_LOG_TARGET, "RDP 远端剪贴板不含 Unicode 文本，忽略");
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
        let response = if request.format == ClipboardFormatId::CF_UNICODETEXT {
            self.resolve_local_text()
        } else {
            // 未通告的格式：本版只支持文本。
            FormatDataResponse::new_error()
        };
        self.pending_response = Some(response);
    }

    fn on_format_data_response(&mut self, response: FormatDataResponse<'_>) {
        info!(
            target: REMOTE_LOG_TARGET,
            is_error = response.is_error(),
            "RDP 收到远端剪贴板数据响应"
        );
        if response.is_error() {
            debug!(target: REMOTE_LOG_TARGET, "RDP 剪贴板远端返回错误响应");
            return;
        }
        match response.to_unicode_string() {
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
                    Err(_) => debug!(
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
        let mut backend = ClipboardBackend::new(tx);
        // 单测不碰真实系统剪贴板：统一注入“无文本”，让结果与开发机环境无关。
        backend.system_text = || None;
        (backend, rx)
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
        assert!(!backend.want_paste);

        backend.on_remote_copy(&[ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT)]);
        assert!(backend.want_paste);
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
        let response = backend.pending_response.take().expect("应生成应答");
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
            let response = backend.pending_response.take().expect("应生成应答");
            assert!(!response.is_error());
            assert_eq!(response.to_unicode_string().unwrap(), "hello");
        }
        // 请求路径只读不取，文本留到下次 set_local_text 覆盖。
        assert_eq!(backend.pending_text.as_deref(), Some("hello"));
    }

    #[test]
    fn format_data_request_reads_system_clipboard_when_cache_empty() {
        let (tx, _rx) = mpsc::channel(4);
        let mut backend = ClipboardBackend::new(tx);
        backend.system_text = || Some("from-system".to_owned());
        backend.on_format_data_request(FormatDataRequest {
            format: ClipboardFormatId::CF_UNICODETEXT,
        });
        let response = backend.pending_response.take().expect("应生成应答");
        assert!(!response.is_error());
        assert_eq!(response.to_unicode_string().unwrap(), "from-system");
        // 按需读到的文本要进缓存：紧随其后的重复拉取不再开系统剪贴板。
        assert_eq!(backend.pending_text.as_deref(), Some("from-system"));
    }

    #[test]
    fn format_data_response_pushes_text_into_channel() {
        let (mut backend, mut rx) = backend();
        backend.on_format_data_response(FormatDataResponse::new_unicode_string("hi"));
        let text = rx.try_recv().expect("应收到文本");
        assert_eq!(text, "hi");
    }
}
