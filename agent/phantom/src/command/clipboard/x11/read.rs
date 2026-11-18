//! 读取 CLIPBOARD 选区：发 `XConvertSelection`，等 `SelectionNotify`，
//! 再把目标应用写回属性的字节流读成 UTF-8 文本。

use std::ffi::c_void;
use std::os::raw::{c_int, c_ulong};
use std::time::Instant;

use red_cell_common::clipboard::{CLIPBOARD_MAX_BYTES, ClipboardResponse};
use x11_dl::xlib::{AnyPropertyType, Atom, CurrentTime, Display, SelectionNotify, XEvent, Xlib};

use super::{
    CLIPBOARD_SELECTION, FORMAT_BITS_U8, GET_TIMEOUT, POLL_INTERVAL, PROP_MAX_UNITS, PROPERTY_ATOM,
    UTF8_STRING_ATOM, X_FALSE, X_TRUE, intern,
};

/// 读取当前 CLIPBOARD 选区里的纯文本。
pub(super) fn read_clipboard() -> ClipboardResponse {
    if std::env::var_os("DISPLAY").is_none() {
        tracing::debug!("未设置 DISPLAY，剪切板读取按平台不支持处理");
        return ClipboardResponse::unsupported_platform();
    }

    let xlib = match Xlib::open() {
        Ok(xlib) => xlib,
        Err(error) => return ClipboardResponse::failed(format!("libX11 不可用: {error}")),
    };

    // SAFETY: 传空指针表示使用 DISPLAY 环境变量；返回的句柄在下方关闭，
    // 不跨线程、不逃逸出本函数。
    let display = unsafe { (xlib.XOpenDisplay)(std::ptr::null()) };
    if display.is_null() {
        // Wayland 原生会话没有 XWayland 时就是这条路径。
        return ClipboardResponse::unsupported_platform();
    }

    // SAFETY: display 由本函数打开且非空，读取期间保持有效。
    let result = unsafe { read_on_display(&xlib, display) };

    // SAFETY: display 由本函数打开，关闭后不再使用。
    unsafe { (xlib.XCloseDisplay)(display) };

    match result {
        Ok(text) => ClipboardResponse::ok(text),
        Err(response) => response,
    }
}

/// 在已打开的 display 上完成一次读取。
///
/// 返回 `Err` 时携带的是可以直接回给服务端的失败响应（含中文原因）。
///
/// # Safety
///
/// `display` 必须是本线程打开的、尚未关闭的有效连接。
unsafe fn read_on_display(xlib: &Xlib, display: *mut Display) -> Result<String, ClipboardResponse> {
    // SAFETY: display 由调用方保证有效；intern 只做 XInternAtom 查询。
    let (clipboard, utf8, property) = unsafe {
        (
            intern(xlib, display, CLIPBOARD_SELECTION),
            intern(xlib, display, UTF8_STRING_ATOM),
            intern(xlib, display, PROPERTY_ATOM),
        )
    };
    let clipboard =
        clipboard.ok_or_else(|| ClipboardResponse::failed("X11 原子 CLIPBOARD 不可用"))?;
    let utf8 = utf8.ok_or_else(|| ClipboardResponse::failed("X11 原子 UTF8_STRING 不可用"))?;
    let property = property.ok_or_else(|| ClipboardResponse::failed("X11 属性原子不可用"))?;

    // SAFETY: display 有效；root 由 display 派生；窗口在函数返回前销毁。
    let window = unsafe {
        let root = (xlib.XDefaultRootWindow)(display);
        (xlib.XCreateSimpleWindow)(display, root, 0, 0, 1, 1, 0, 0, 0)
    };
    if window == 0 {
        return Err(ClipboardResponse::failed("XCreateSimpleWindow 失败"));
    }

    // SAFETY: display / window 均有效；参数是 X11 约定的选区转换请求。
    unsafe {
        (xlib.XConvertSelection)(display, clipboard, utf8, property, window, CurrentTime);
        (xlib.XFlush)(display);
    }

    let deadline = Instant::now() + GET_TIMEOUT;
    let mut notified: Option<Atom> = None;
    'wait: while Instant::now() < deadline {
        loop {
            // SAFETY: display 有效；XPending 只读事件队列长度。
            let pending = unsafe { (xlib.XPending)(display) };
            if pending <= 0 {
                break;
            }
            // SAFETY: XEvent 是 C 联合体，全零是合法初值；XNextEvent 填实。
            let mut event: XEvent = unsafe { std::mem::zeroed() };
            // SAFETY: event 是栈上有效可写对象。
            unsafe { (xlib.XNextEvent)(display, &mut event) };
            if event.get_type() == SelectionNotify {
                // SAFETY: get_type() 已确认 union 活动成员是 selection。
                let selection = unsafe { event.selection };
                if selection.selection == clipboard && selection.requestor == window {
                    notified = Some(selection.property);
                    break 'wait;
                }
            }
        }
        std::thread::sleep(POLL_INTERVAL);
    }

    let Some(property_atom) = notified else {
        // SAFETY: window 由本函数创建且尚未销毁。
        unsafe { (xlib.XDestroyWindow)(display, window) };
        return Err(ClipboardResponse::failed("等待 X11 剪切板响应超时"));
    };

    // property == 0 表示选区所有者拒绝了转换：多数情况是剪切板里没有文本
    // （例如只放了图片），按「空文本」返回，而不是报失败。
    if property_atom == 0 {
        // SAFETY: window 由本函数创建且尚未销毁。
        unsafe { (xlib.XDestroyWindow)(display, window) };
        return Ok(String::new());
    }

    // SAFETY: 参数来自同一次读取流程中的 display 与窗口。
    let result = unsafe { read_property(xlib, display, window, property_atom) };
    // SAFETY: property 由本函数读取后清理；window 由本函数创建。
    unsafe {
        (xlib.XDeleteProperty)(display, window, property_atom);
        (xlib.XDestroyWindow)(display, window);
    }
    result
}

/// 把属性内容读成字符串。
///
/// # Safety
///
/// 参数必须来自同一次读取流程中已打开的 display 与窗口。
unsafe fn read_property(
    xlib: &Xlib,
    display: *mut Display,
    window: c_ulong,
    property: Atom,
) -> Result<String, ClipboardResponse> {
    let mut actual_type: Atom = 0;
    let mut actual_format: c_int = 0;
    let mut item_count: c_ulong = 0;
    let mut bytes_after: c_ulong = 0;
    let mut data: *mut u8 = std::ptr::null_mut();

    // SAFETY: 所有输出参数都是本栈帧上的有效对象；data 由 Xlib 分配、下方释放。
    let status = unsafe {
        (xlib.XGetWindowProperty)(
            display,
            window,
            property,
            0,
            PROP_MAX_UNITS,
            X_TRUE,
            AnyPropertyType as c_ulong,
            &mut actual_type,
            &mut actual_format,
            &mut item_count,
            &mut bytes_after,
            &mut data,
        )
    };

    // 先把数据复制出来再释放 Xlib 缓冲区，避免在错误分支里漏掉 XFree。
    let outcome = if status != 0 {
        Err(ClipboardResponse::failed(format!("XGetWindowProperty 失败: {status}")))
    } else if bytes_after > 0 {
        Err(ClipboardResponse::too_large())
    } else if actual_format != FORMAT_BITS_U8 {
        Err(ClipboardResponse::failed(format!(
            "剪切板内容不是 8 位文本属性（format={actual_format}）"
        )))
    } else {
        let unit = usize::try_from(actual_format).unwrap_or(0) / 8;
        let len = usize::try_from(item_count).unwrap_or(usize::MAX).saturating_mul(unit);
        if len > CLIPBOARD_MAX_BYTES {
            Err(ClipboardResponse::too_large())
        } else if data.is_null() {
            Ok(String::new())
        } else {
            // SAFETY: data 非空，Xlib 保证至少有 item_count 个单元可读。
            let bytes = unsafe { std::slice::from_raw_parts(data, len) };
            String::from_utf8(bytes.to_vec()).map_err(|error| {
                ClipboardResponse::failed(format!("剪切板文本不是合法 UTF-8: {error}"))
            })
        }
    };

    if !data.is_null() {
        // SAFETY: data 由 XGetWindowProperty 分配，且这里只释放一次。
        unsafe { (xlib.XFree)(data.cast::<c_void>()) };
    }
    outcome
}
