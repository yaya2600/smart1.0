//! `CommandClipboard`（2610）的 X11 实现：选区读取与选区应答。
//!
//! 只做 FFI 与协议细节：编解码、回执包装留在父模块 `clipboard.rs`，
//! 平台边界（无 `DISPLAY` / Wayland）在 [`apply`] 入口统一判定。
//! 读取在 [`read`] 子模块，写入与选区服务在 [`serve`] 子模块。

mod read;
mod serve;

use std::os::raw::{c_char, c_int};
use std::time::Duration;

use red_cell_common::clipboard::{
    CLIPBOARD_MAX_BYTES, ClipboardOp, ClipboardRequest, ClipboardResponse,
};
use x11_dl::xlib::{Atom, Display, Xlib};

/// 标准选区名：桌面「复制 / 粘贴」用的 CLIPBOARD（不是 PRIMARY）。
pub(super) const CLIPBOARD_SELECTION: &str = "CLIPBOARD";

/// 目标类型：UTF-8 文本。现代 X11 应用都优先提供这个类型。
pub(super) const UTF8_STRING_ATOM: &str = "UTF8_STRING";

/// 读取结果落在这个属性上；名字带进程前缀，避免与目标应用自身的属性撞名。
pub(super) const PROPERTY_ATOM: &str = "SMARTLINK_CLIPBOARD";

/// 读取时等待 `SelectionNotify` 的上限，单位毫秒。
///
/// 本地 X11 往返通常在个位数毫秒；3 秒足够覆盖刚启动、正忙着重建界面的
/// 目标应用，同时不让一次 2610 任务长时间占住阻塞线程。
pub(super) const GET_TIMEOUT: Duration = Duration::from_millis(3000);

/// 等待「拿到选区所有权」的上限，单位毫秒。
pub(super) const OWNER_TIMEOUT: Duration = Duration::from_millis(2000);

/// 事件轮询间隔，单位毫秒。Xlib 没有 poll，用「查队列 + 睡眠」代替。
pub(super) const POLL_INTERVAL: Duration = Duration::from_millis(5);

/// 属性格式：每单元 8 位（纯文本字节流）。
pub(super) const FORMAT_BITS_U8: c_int = 8;

/// 属性格式：每单元 32 位（`TARGETS` 列表里的 Atom）。
pub(super) const FORMAT_BITS_U32: c_int = 32;

/// 一个 32 位单元占用的字节数，用于把「单元数」换算成字节数。
const BYTES_PER_U32_UNIT: usize = 4;

/// 一次 `XGetWindowProperty` 最多取的 32 位单元数。
///
/// 取上限 +1 个单元：读到超过 256 KiB 时能靠 `bytes_after` / 总字节数判定
/// `TooLarge`，而不是把超长内容静默截断。
pub(super) const PROP_MAX_UNITS: i64 = (CLIPBOARD_MAX_BYTES / BYTES_PER_U32_UNIT + 1) as i64;

/// `XSendEvent` / `XConvertSelection` 的布尔参数：假。
pub(super) const X_FALSE: c_int = 0;

/// `XSendEvent` / `XConvertSelection` 的布尔参数：真。
pub(super) const X_TRUE: c_int = 1;

/// 执行一条剪切板请求。
pub(super) fn apply(request: &ClipboardRequest) -> ClipboardResponse {
    match request.op {
        ClipboardOp::Get => read::read_clipboard(),
        ClipboardOp::Set => serve::write_clipboard(&request.text),
    }
}

/// 把 C 字符串形式的原子名解析成 Atom；名字非法时返回 `None`。
///
/// # Safety
///
/// `display` 必须是有效连接。
pub(super) unsafe fn intern(xlib: &Xlib, display: *mut Display, name: &str) -> Option<Atom> {
    let c_name = std::ffi::CString::new(name).ok()?;
    // SAFETY: c_name 是有效的 NUL 结尾字符串；display 由调用方保证有效。
    // 第三个参数 False 表示「不存在就创建」。
    let atom = unsafe { (xlib.XInternAtom)(display, c_name.as_ptr() as *const c_char, X_FALSE) };
    if atom == 0 { None } else { Some(atom) }
}
