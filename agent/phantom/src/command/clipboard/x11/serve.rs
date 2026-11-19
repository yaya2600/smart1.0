//! 写入 CLIPBOARD 选区：抢所有权 → 回报调用方 → 在后台线程应答后续读取。
//!
//! X11 剪切板内容归「选区所有者窗口」所有：窗口一销毁，内容就没了。因此
//! `Set` 完成后保持所有权 [`SET_HOLD_SECONDS`] 秒，留给桌面剪贴板管理器
//! （klipper / GNOME / xfce4-clipman）抓走并接管；超时后内容丢失，属于
//! v1 已知限制。

use std::os::raw::c_int;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use red_cell_common::clipboard::{CLIPBOARD_MAX_BYTES, ClipboardResponse};
use x11_dl::xlib::{
    Atom, CurrentTime, Display, PropModeReplace, SelectionClear, SelectionNotify, SelectionRequest,
    XA_ATOM, XA_STRING, XEvent, XSelectionEvent, Xlib,
};

use super::{
    CLIPBOARD_SELECTION, FORMAT_BITS_U8, FORMAT_BITS_U32, OWNER_TIMEOUT, POLL_INTERVAL,
    UTF8_STRING_ATOM, X_FALSE, X_TRUE, intern,
};

/// `Set` 之后保持选区所有权的时长，单位秒。
pub(super) const SET_HOLD_SECONDS: u64 = 30;

/// 写入 CLIPBOARD 选区，并在后台线程里保持所有权一段时间。
pub(super) fn write_clipboard(text: &str) -> ClipboardResponse {
    let bytes = text.as_bytes();
    if bytes.len() > CLIPBOARD_MAX_BYTES {
        return ClipboardResponse::too_large();
    }
    if std::env::var_os("DISPLAY").is_none() {
        tracing::debug!("未设置 DISPLAY，剪切板写入按平台不支持处理");
        return ClipboardResponse::unsupported_platform();
    }

    let owned = text.to_owned();
    let (ready_tx, ready_rx) = mpsc::channel::<ClipboardResponse>();
    let spawned = std::thread::Builder::new()
        .name("clipboard-owner".to_owned())
        .spawn(move || serve_selection(&owned, &ready_tx));

    if let Err(error) = spawned {
        return ClipboardResponse::failed(format!("无法启动剪切板线程: {error}"));
    }

    match ready_rx.recv_timeout(OWNER_TIMEOUT) {
        Ok(response) => response,
        Err(RecvTimeoutError::Timeout) => ClipboardResponse::failed("等待 X11 剪切板所有权超时"),
        Err(RecvTimeoutError::Disconnected) => {
            ClipboardResponse::failed("剪切板线程在拿到所有权前退出")
        }
    }
}

/// 后台线程主体：独占一条 X11 连接，先抢所有权，再应答选区请求。
///
/// `ready` 只用于把「是否拿到所有权」回报给调用方；之后的选区服务是
/// 单向的，失败也只是内容提前失效，不再需要通知。
fn serve_selection(text: &str, ready: &Sender<ClipboardResponse>) {
    let xlib = match Xlib::open() {
        Ok(xlib) => xlib,
        Err(error) => {
            let _ = ready.send(ClipboardResponse::failed(format!("libX11 不可用: {error}")));
            return;
        }
    };

    // SAFETY: 这条连接只在本线程使用，函数返回前关闭。
    let display = unsafe { (xlib.XOpenDisplay)(std::ptr::null()) };
    if display.is_null() {
        let _ = ready.send(ClipboardResponse::unsupported_platform());
        return;
    }

    // SAFETY: display 为本线程新开且非空；所有资源在函数返回前释放，
    // 所有 FFI 调用都发生在同一条连接上。
    unsafe {
        let Some(clipboard) = intern(&xlib, display, CLIPBOARD_SELECTION) else {
            let _ = ready.send(ClipboardResponse::failed("X11 原子 CLIPBOARD 不可用"));
            (xlib.XCloseDisplay)(display);
            return;
        };
        let Some(utf8) = intern(&xlib, display, UTF8_STRING_ATOM) else {
            let _ = ready.send(ClipboardResponse::failed("X11 原子 UTF8_STRING 不可用"));
            (xlib.XCloseDisplay)(display);
            return;
        };
        let targets = intern(&xlib, display, "TARGETS").unwrap_or(0);

        let root = (xlib.XDefaultRootWindow)(display);
        let window = (xlib.XCreateSimpleWindow)(display, root, 0, 0, 1, 1, 0, 0, 0);
        if window == 0 {
            let _ = ready.send(ClipboardResponse::failed("XCreateSimpleWindow 失败"));
            (xlib.XCloseDisplay)(display);
            return;
        }

        (xlib.XSetSelectionOwner)(display, clipboard, window, CurrentTime);
        (xlib.XFlush)(display);

        if (xlib.XGetSelectionOwner)(display, clipboard) != window {
            let _ = ready.send(ClipboardResponse::failed("X11 剪切板所有权被其他程序抢占"));
            (xlib.XDestroyWindow)(display, window);
            (xlib.XCloseDisplay)(display);
            return;
        }

        let _ = ready.send(ClipboardResponse::ok(String::new()));

        let deadline = Instant::now() + Duration::from_secs(SET_HOLD_SECONDS);
        'serve: while Instant::now() < deadline {
            while (xlib.XPending)(display) > 0 {
                let mut event: XEvent = std::mem::zeroed();
                (xlib.XNextEvent)(display, &mut event);
                // 用相等比较而不是 match 模式：x11-dl 的这两个常量名是驼峰，
                // 放进模式位会触发 non_upper_case_globals 告警。
                let event_type = event.get_type();
                if event_type == SelectionClear {
                    // 别的程序拿走了选区：立即退出，不再占着连接。
                    break 'serve;
                }
                if event_type == SelectionRequest {
                    answer_request(&xlib, display, &event, utf8, targets, text.as_bytes());
                }
            }
            std::thread::sleep(POLL_INTERVAL);
        }

        (xlib.XDestroyWindow)(display, window);
        (xlib.XCloseDisplay)(display);
    }
}

/// 应答一条 `SelectionRequest`，把文本写进请求方指定的属性再回 `SelectionNotify`。
///
/// # Safety
///
/// `event` 必须来自 `display` 的事件队列；`display` 必须有效。
unsafe fn answer_request(
    xlib: &Xlib,
    display: *mut Display,
    event: &XEvent,
    utf8: Atom,
    targets: Atom,
    text: &[u8],
) {
    // SAFETY: 调用方保证 event 的活动成员是 selection_request。
    let request = unsafe { event.selection_request };
    // 请求方没指定属性时按 ICCCM 约定用 target 作为属性名。
    let property = if request.property == 0 { request.target } else { request.property };

    let mut handled = false;
    if targets != 0 && request.target == targets {
        let supported = [utf8, XA_STRING];
        let count = c_int::try_from(supported.len()).unwrap_or(c_int::MAX);
        // SAFETY: requestor / property 均来自事件；supported 是有效数组。
        unsafe {
            (xlib.XChangeProperty)(
                display,
                request.requestor,
                property,
                XA_ATOM,
                FORMAT_BITS_U32,
                PropModeReplace,
                supported.as_ptr().cast::<u8>(),
                count,
            );
        }
        handled = true;
    } else if request.target == utf8 || request.target == XA_STRING {
        let count = c_int::try_from(text.len()).unwrap_or(c_int::MAX);
        // SAFETY: text 是有效切片，长度按 count 传入。
        unsafe {
            (xlib.XChangeProperty)(
                display,
                request.requestor,
                property,
                request.target,
                FORMAT_BITS_U8,
                PropModeReplace,
                text.as_ptr(),
                count,
            );
        }
        handled = true;
    }

    // SAFETY: XEvent 联合体全零合法，随后只写 selection 成员。
    let mut notify: XEvent = unsafe { std::mem::zeroed() };
    // 写 union 成员本身是安全操作（读才需要 unsafe）；结构体各字段来自原事件。
    notify.selection = XSelectionEvent {
        type_: SelectionNotify,
        serial: 0,
        send_event: X_TRUE,
        display,
        requestor: request.requestor,
        selection: request.selection,
        target: request.target,
        property: if handled { property } else { 0 },
        time: request.time,
    };
    // SAFETY: notify 是本栈帧上的有效事件对象。
    unsafe {
        (xlib.XSendEvent)(display, request.requestor, X_FALSE, 0, &mut notify);
        (xlib.XFlush)(display);
    }
}
